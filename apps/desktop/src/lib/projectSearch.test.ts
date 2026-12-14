/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import { searchProjects } from "./projectSearch.ts";

const projects = Array.from({ length: 485 }, (_, i) => ({
  name: "project-" + i, rootPath: "C:\\Work\\Repo-" + i, remote: i === 407 ? "host/Org/Special" : null,
  paths: ["/Other/Worktree-" + i],
}));
test("palette searches beyond its display cap and ranks exact names ahead of substrings", () => {
  assert.equal(searchProjects(projects, " Project-407 ", 30)[0], projects[407]);
  assert.equal(searchProjects(projects.slice().reverse(), "project-1", 5)[0], projects[1]);
  assert.equal(searchProjects(projects, "", 5).length, 5);
  assert.equal(searchProjects(projects, "project-", 30).length, 30);
});
test("project filter matches normalized paths, remote and aliases", () => {
  for (const needle of ["c:/work/repo-407", "org/special", "OTHER/workTREE-407"]) {
    assert.deepEqual(searchProjects(projects, needle), [projects[407]]);
  }
  assert.deepEqual(searchProjects(projects, "missing"), []);
});
