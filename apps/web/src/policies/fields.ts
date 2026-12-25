// The editor's fields come from the policy schema. Only the words are written
// here, and the type check fails when a schema field has none.

import schema from "../../../../contracts/v1/policy.schema.json";

type Properties = typeof schema.properties;
export type Path = Exclude<
  {
    [K in keyof Properties]: Properties[K] extends { properties: infer P }
      ? `${K}.${keyof P & string}`
      : K;
  }[keyof Properties],
  "version"
>;

export const GROUPS = [
  "Strategy",
  "Model roles",
  "Audience",
  "Streaming",
  "Budgets",
  "Privacy",
  "Retained context",
] as const;

interface Words {
  group: (typeof GROUPS)[number];
  label: string;
  help: string;
  /** Why one workload cannot change it. */
  fixed?: string;
}

export const WORDS: Record<Path, Words> = {
  mode: {
    group: "Strategy",
    label: "Mode",
    help: "observe records only; compare runs experiments; active changes requests.",
  },
  strategy: { group: "Strategy", label: "Strategy", help: "What active mode may do to a request." },
  "models.main": { group: "Model roles", label: "Main model", help: "A model alias, or requested." },
  "models.compressor": { group: "Model roles", label: "Compressor model", help: "Reduces input." },
  "models.renderer": { group: "Model roles", label: "Renderer model", help: "Writes final output." },
  "models.allowed": {
    group: "Model roles",
    label: "Allowed models",
    help: "Model aliases, separated by commas.",
  },
  allow_main_model_substitution: {
    group: "Model roles",
    label: "May replace the main model",
    help: "Unchecked keeps the model the client asked for.",
  },
  "output.audience": { group: "Audience", label: "Audience", help: "Who reads the answer." },
  "output.format": { group: "Audience", label: "Output format", help: "exact forbids rewriting." },
  "output.streaming": {
    group: "Streaming",
    label: "Streaming",
    help: "preserve keeps the provider's stream; buffered may hold it back.",
  },
  "limits.max_spend_usd": {
    group: "Budgets",
    label: "Spending cap per run (USD)",
    help: "Zero denies every priced call.",
  },
  "limits.deadline_ms": { group: "Budgets", label: "Deadline (ms)", help: "The whole request." },
  "limits.max_extra_calls": { group: "Budgets", label: "Extra calls", help: "Beyond the first." },
  "limits.max_recovery_rounds": {
    group: "Budgets",
    label: "Recovery rounds",
    help: "To fetch removed text again.",
  },
  "limits.max_repairs": { group: "Budgets", label: "Repairs", help: "Of a rejected answer." },
  "limits.min_estimated_savings_fraction": {
    group: "Budgets",
    label: "Smallest estimated saving",
    help: "A fraction from 0 to 1 below which nothing is changed.",
  },
  "privacy.allowed_connections": {
    group: "Privacy",
    label: "Allowed connections",
    help: "Where requests may be sent. An empty list allows none.",
  },
  "privacy.local_only": {
    group: "Privacy",
    label: "Local only",
    help: "Send only to a runtime or mock on this machine. Once on, no lower layer turns it off.",
  },
  "privacy.capture_content": {
    group: "Privacy",
    label: "Capture content",
    help: "Unchecked stops capture for this workload.",
  },
  "privacy.storage": {
    group: "Privacy",
    label: "Storage",
    help: "What is stored about runs.",
    fixed: "Storage is set for the whole installation, in its configuration file.",
  },
  "privacy.source_retention": {
    group: "Privacy",
    label: "Source retention",
    help: "How long removed source text can be fetched again.",
  },
  exact_spans: {
    group: "Retained context",
    label: "Keep exactly",
    help: "Kinds of text that are never reworded.",
  },
  protect_current_user_message: {
    group: "Retained context",
    label: "Keep the current user message",
    help: "Never change what the person just wrote.",
  },
  preserve_cached_prefix: {
    group: "Retained context",
    label: "Keep the cached prefix",
    help: "Do not change text the provider has cached.",
  },
};

export type Kind = "enum" | "bool" | "integer" | "decimal" | "alias" | "enumList" | "aliasList";

interface Node {
  type?: string | string[];
  enum?: string[];
  items?: Node;
  properties?: Record<string, Node>;
}

export interface Field extends Words {
  path: Path;
  kind: Kind;
  options: string[];
}

function kind(node: Node): Kind {
  if (node.enum) return "enum";
  if (node.type === "boolean") return "bool";
  if (node.type === "integer") return "integer";
  if (node.type === "array") return node.items?.enum ? "enumList" : "aliasList";
  if (Array.isArray(node.type)) return "decimal";
  return "alias";
}

const leaves = Object.entries(schema.properties as unknown as Record<string, Node>)
  .filter(([name]) => name !== "version")
  .flatMap(([name, node]): [string, Node][] =>
    node.properties
      ? Object.entries(node.properties).map(([inner, leaf]) => [`${name}.${inner}`, leaf])
      : [[name, node]],
  );

export const SCHEMA_PATHS = leaves.map(([path]) => path);

export const FIELDS: Field[] = leaves.map(([name, node]) => {
  const path = name as Path;
  return {
    ...WORDS[path],
    path,
    kind: kind(node),
    options: node.enum ?? node.items?.enum ?? [],
  };
});
