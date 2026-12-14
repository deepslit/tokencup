import type { ProjectSummary } from "@tokencup/contract";

export type ProjectMatch = Pick<ProjectSummary, "name" | "rootPath" | "remote" | "paths">;
const normalize = (v: string) => v.trim().replaceAll("\\", "/").toLowerCase();

/** Name matches first. Preserve the dashboard's cost ordering within each rank.
 * Limit the output, never the candidates. Accept Windows and POSIX path separators. */
export function searchProjects<T extends ProjectMatch>(projects: T[], search: string, limit = Infinity): T[] {
  const needle = normalize(search);
  if (!needle) return limit >= projects.length ? projects : projects.slice(0, limit);
  const results: T[][] = [[], [], [], []];
  for (const p of projects) {
    const name = normalize(p.name);
    if (name === needle) results[0].push(p);
    else if (name.startsWith(needle)) results[1].push(p);
    else if (name.includes(needle)) results[2].push(p);
    else if (normalize(p.rootPath).includes(needle) || (p.remote && normalize(p.remote).includes(needle))
      || p.paths.some((path) => normalize(path).includes(needle))) results[3].push(p);
  }
  return results.flat().slice(0, limit);
}
