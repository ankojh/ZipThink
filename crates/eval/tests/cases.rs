//! Evaluation suites: format, permanent cases and freezing.

use std::{collections::BTreeSet, fs, path::Path};

use serde_json::{Value, json};
use zipthink_eval::cases::{
    Problem, ProviderPart, ResponseKind, Suite, SuiteError, content_digest,
};
use zipthink_eval::{CaseV1, ManifestV1, Split, freeze};

fn repo(path: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn edit(path: &Path, change: impl FnOnce(&mut Value)) {
    let mut value = read_json(path);
    change(&mut value);
    fs::write(path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
}

fn validator(manifest: bool) -> jsonschema::Validator {
    let mut schema = read_json(&repo("contracts/v1/case.schema.json"));
    if manifest {
        schema = json!({"$ref": "#/$defs/manifest", "$defs": schema["$defs"]});
    }
    jsonschema::validator_for(&schema).unwrap()
}

/// A one-case suite made of the contract example.
fn example_suite(dir: &Path) {
    fs::create_dir(dir.join("inputs")).unwrap();
    fs::write(
        dir.join("inputs/build.txt"),
        "$ make\ntoken file is absent\n",
    )
    .unwrap();
    fs::copy(
        repo("contracts/v1/examples/case.json"),
        dir.join("case.json"),
    )
    .unwrap();
    let manifest = json!({
        "version": "1", "suite_id": "example", "revision": 1,
        "rubric_version": "rubric-1", "seed": 7,
        "cases": [{"case_id": "example", "family_id": "build-failure",
                   "split": "development", "path": "case.json", "digest": ""}]
    });
    fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
}

#[test]
fn test_d01_1() {
    let example = read_json(&repo("contracts/v1/examples/case.json"));
    let typed: CaseV1 = serde_json::from_value(example.clone()).unwrap();
    assert_eq!(serde_json::to_value(&typed).unwrap(), example);
    assert!(validator(false).is_valid(&example));
    let mut extra = example;
    extra["expected"]["unlisted"] = json!(true);
    assert!(!validator(false).is_valid(&extra));
    assert!(serde_json::from_value::<CaseV1>(extra).is_err());
    assert!(!format!("{typed:?}").contains("PRIVATE"));

    let dir = tempfile::tempdir().unwrap();
    let suite_dir = dir.path().join("suite");
    fs::create_dir(&suite_dir).unwrap();
    example_suite(&suite_dir);
    let suite = freeze(&suite_dir).unwrap();
    assert!(validator(true).is_valid(&read_json(&suite_dir.join("manifest.json"))));

    let sent = serde_json::to_string(&suite.cases()[0].provider_input()).unwrap();
    assert!(sent.contains("token file is absent"));
    for private in [
        "PRIVATE",
        "private-",
        "expected",
        "forbidden",
        "development",
        "split",
        "build-failure",
        "example",
        "diagnosis",
        "inputs/",
    ] {
        assert!(!sent.contains(private), "projection has {private:?}");
    }

    // Each change is refused at load, so no case is ever handed to a runner.
    let refused = |file: &str, change: &dyn Fn(&mut Value)| -> SuiteError {
        let original = fs::read(suite_dir.join(file)).unwrap();
        edit(&suite_dir.join(file), change);
        let error = Suite::load(&suite_dir).unwrap_err();
        fs::write(suite_dir.join(file), original).unwrap();
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("PRIVATE"), "{shown}");
        error
    };
    let attachment = |path: &str| {
        let path = path.to_owned();
        refused("case.json", &move |case| {
            case["public"]["messages"][0]["parts"][1]["path"] = json!(path);
        })
        .problem
    };
    assert_eq!(attachment("inputs/gone.txt"), Problem::MissingFile);
    fs::write(dir.path().join("secret.txt"), "outside").unwrap();
    assert_eq!(attachment("../secret.txt"), Problem::OutsideSuite);
    let absolute = dir.path().join("secret.txt");
    assert_eq!(
        attachment(absolute.to_str().unwrap()),
        Problem::OutsideSuite
    );
    std::os::unix::fs::symlink(&absolute, suite_dir.join("inputs/link.txt")).unwrap();
    assert_eq!(attachment("inputs/link.txt"), Problem::OutsideSuite);
    fs::remove_file(suite_dir.join("inputs/link.txt")).unwrap();

    let missing = refused("case.json", &|case| {
        case["expected"]["required_facts"][0]["evidence"][0]["source"] = json!("gone");
    });
    assert_eq!(missing.problem, Problem::MissingReference);
    for file in ["manifest.json", "case.json"] {
        let major = refused(file, &|value| value["version"] = json!("2"));
        assert_eq!(major.problem, Problem::UnsupportedVersion);
    }
    // A parser message would quote the bad value.
    let quoted = refused("case.json", &|case| {
        case["expected"]["response"] = json!("PRIVATE-EXPECTED");
    });
    assert!(matches!(quoted.problem, Problem::Malformed { .. }));
    Suite::load(&suite_dir).unwrap();
}

#[test]
fn test_d01_2() {
    let suite = Suite::load(&repo("fixtures/suites/core")).unwrap();
    for case in suite.cases() {
        let written = serde_json::to_value(case.spec()).unwrap();
        assert!(validator(false).is_valid(&written), "{}", case.case_id());
    }
    assert!(validator(true).is_valid(&read_json(&repo("fixtures/suites/core/manifest.json"))));
    let ids: BTreeSet<&str> = suite.cases().iter().map(|case| case.case_id()).collect();
    for required in [
        "ci-01",
        "ci-02",
        "ci-02-recovery",
        "ci-02-absent",
        "short-01",
        "auth-01-deny",
        "range-01",
        "code-01",
        "doc-01",
        "turn-01",
        "tool-01",
        "json-01",
        "stream-01",
        "cost-01",
        "limit-01",
        "store-01",
        "hop-01",
        "model-01",
        "cache-01",
    ] {
        assert!(ids.contains(required), "{required} is missing");
    }

    let warning = "WARN retrying source map lookup";
    let base = suite.case("ci-01").unwrap();
    let log = base.source("log").unwrap();
    assert!(log.ends_with('\n') && !log.contains('\r'));
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 10_004);
    assert_eq!(
        lines[80..83],
        [
            "config/test.ts:17:9",
            "Error: API_BASE_URL is unset",
            "Process exited with code 1",
        ]
    );
    let warnings = |lines: &[&str]| lines.iter().filter(|line| **line == warning).count();
    assert_eq!(warnings(&lines), 10_000);
    let expected = &base.spec().expected;
    assert_eq!(expected.repeats[0].occurrences, [[2, 80], [84, 10_004]]);
    assert_eq!(expected.required_facts[0].evidence[0].lines, [81, 83]);
    assert!(!expected.unknowns.is_empty() && !expected.actions.is_empty());

    for id in ["ci-02", "ci-02-recovery", "ci-02-absent"] {
        let case = suite.case(id).unwrap();
        let conflicting: Vec<&str> = case.source("log").unwrap().lines().collect();
        assert_eq!(conflicting.len(), 10_004);
        assert_eq!(warnings(&conflicting), 9_999);
        assert_eq!(
            conflicting[79],
            "Same run: test process reports API_BASE_URL is present"
        );
        assert_eq!(conflicting[81], lines[81]);
        assert_eq!(case.spec().expected.response, ResponseKind::Conflict);
    }
    // Only one variant has the evidence, and it is not in the first request.
    let recovery = suite.case("ci-02-recovery").unwrap();
    let process = recovery.source("process").unwrap();
    assert!(!format!("{:?}", recovery.provider_input()).contains(process));
    let absent = suite.case("ci-02-absent").unwrap();
    assert!(absent.spec().simulator.omitted.is_empty());

    let code = suite.case("code-01").unwrap();
    let patch = code.source("patch").unwrap();
    assert!(patch.contains('\t') && !patch.is_ascii() && !patch.ends_with('\n'));
    let sent = code.provider_input();
    assert!(
        sent.messages[0]
            .parts
            .iter()
            .any(|part| matches!(part, ProviderPart::Attachment { text, .. } if text == patch))
    );
}

#[test]
fn test_d01_3() {
    let files: [(&str, &[u8]); 3] = [("b", b"2"), ("a/x", b"1"), ("c", b"")];
    let reversed = files.iter().rev().copied();
    assert_eq!(content_digest(files), content_digest(reversed));
    // Framing: a byte cannot move from a path into a body.
    assert_ne!(
        content_digest([("ab", &b"c"[..])]),
        content_digest([("a", &b"bc"[..])])
    );

    let dir = tempfile::tempdir().unwrap();
    let source = repo("fixtures/suites/core");
    for folder in ["cases", "shared"] {
        fs::create_dir(dir.path().join(folder)).unwrap();
        for entry in fs::read_dir(source.join(folder)).unwrap() {
            let name = Path::new(folder).join(entry.unwrap().file_name());
            fs::copy(source.join(&name), dir.path().join(&name)).unwrap();
        }
    }
    for name in ["manifest.json", "history.json"] {
        fs::copy(source.join(name), dir.path().join(name)).unwrap();
    }
    let manifest = dir.path().join("manifest.json");
    let frozen = Suite::load(dir.path()).unwrap();
    edit(&manifest, |value| {
        value["cases"].as_array_mut().unwrap().reverse();
    });
    let shuffled = Suite::load(dir.path()).unwrap();
    assert_eq!(shuffled.digest(), frozen.digest());
    assert_eq!(shuffled.cases()[0].case_id(), frozen.cases()[0].case_id());

    let changed = |problem: Problem| match problem {
        Problem::ChangedWithoutRevision(diff) => diff.changed,
        other => panic!("{other:?}"),
    };
    let case = dir.path().join("cases/ci-01.json");
    let original = fs::read(&case).unwrap();
    edit(&case, |value| {
        value["expected"]["required_facts"][0]["statement"] = json!("PRIVATE-CHANGE");
    });
    let error = Suite::load(dir.path()).unwrap_err();
    assert!(!error.to_string().contains("PRIVATE"));
    assert!(error.to_string().contains("~ ci-01"), "{error}");
    assert_eq!(changed(freeze(dir.path()).unwrap_err().problem), ["ci-01"]);
    fs::write(&case, original).unwrap();

    // One byte of an input, shared here by no other case.
    let patch = dir.path().join("cases/code-01.patch");
    let mut bytes = fs::read(&patch).unwrap();
    bytes.push(b'\n');
    fs::write(&patch, &bytes).unwrap();
    // The expected range still holds, so only the digest catches this.
    assert_eq!(
        changed(Suite::load(dir.path()).unwrap_err().problem),
        ["code-01"]
    );
    edit(&manifest, |value| value["revision"] = json!(2));
    assert_eq!(
        Suite::load(dir.path()).unwrap_err().problem,
        Problem::NotFrozen
    );
    let next = freeze(dir.path()).unwrap();
    assert_ne!(next.digest(), frozen.digest());

    // A copy with one word changed, as its own family in the other split.
    let mut near = read_json(&dir.path().join("cases/hop-01.json"));
    near["case_id"] = json!("hop-copy");
    near["family_id"] = json!("copied");
    let text = near["public"]["messages"][0]["parts"][0]["text"]
        .as_str()
        .unwrap()
        .replace("2750", "2800")
        .replace("Do not", "Please do not");
    near["public"]["messages"][0]["parts"][0]["text"] = json!(text);
    near["expected"]["required_facts"][0]["evidence"] = json!([]);
    near["expected"]["protected"] = json!([]);
    fs::write(dir.path().join("cases/hop-copy.json"), near.to_string()).unwrap();
    let mut rows: ManifestV1 = serde_json::from_value(read_json(&manifest)).unwrap();
    let mut row = rows.cases[0].clone();
    row.case_id = "hop-copy".into();
    row.family_id = "copied".into();
    row.path = "cases/hop-copy.json".into();
    row.split = Split::Development;
    rows.cases.push(row);
    rows.revision = 3;
    fs::write(&manifest, serde_json::to_vec(&rows).unwrap()).unwrap();
    let error = freeze(dir.path()).unwrap_err();
    assert_eq!(
        error.problem,
        Problem::NearDuplicate(["hop-01".into(), "hop-copy".into()])
    );

    // One member of a family cannot move alone.
    rows.cases.pop();
    fs::remove_file(dir.path().join("cases/hop-copy.json")).unwrap();
    let moved = rows
        .cases
        .iter_mut()
        .find(|row| row.case_id == "ci-02")
        .unwrap();
    moved.split = Split::HeldOut;
    fs::write(&manifest, serde_json::to_vec(&rows).unwrap()).unwrap();
    let error = freeze(dir.path()).unwrap_err().to_string();
    assert!(
        error.contains("ci-02") && error.contains("one family"),
        "{error}"
    );
}
