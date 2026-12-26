import { useSession } from "../app/SessionProvider";

/** Shows the projects the gateway reports. A configuration holds one today. */
export function ProjectPicker({ projects }: { projects: string[] }) {
  const { state, selectProject } = useSession();
  if (state.phase !== "signed_in") return null;
  return (
    <label className="project">
      Project
      <select value={state.project} onChange={(event) => selectProject(event.target.value)}>
        {projects.map((project) => (
          <option key={project}>{project}</option>
        ))}
      </select>
    </label>
  );
}
