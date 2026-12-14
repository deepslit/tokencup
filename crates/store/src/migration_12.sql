CREATE TABLE git_repos (
    id TEXT PRIMARY KEY,
    last_read_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE git_projects (
    project_id TEXT PRIMARY KEY,
    root_path TEXT NOT NULL,
    repo_id TEXT NOT NULL REFERENCES git_repos(id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE INDEX git_projects_repo ON git_projects(repo_id);

CREATE TABLE git_branch_tips (
    repo_id TEXT NOT NULL REFERENCES git_repos(id) ON DELETE CASCADE,
    branch TEXT NOT NULL,
    tip TEXT NOT NULL,
    PRIMARY KEY (repo_id, branch)
) STRICT, WITHOUT ROWID;

CREATE TABLE git_commits (
    repo_id TEXT NOT NULL REFERENCES git_repos(id) ON DELETE CASCADE,
    hash TEXT NOT NULL,
    first_parent TEXT,
    second_parent TEXT,
    ts_ms INTEGER NOT NULL,
    subject TEXT NOT NULL,
    mine INTEGER NOT NULL,
    files INTEGER NOT NULL,
    added INTEGER NOT NULL,
    removed INTEGER NOT NULL,
    pr_number INTEGER,
    PRIMARY KEY (repo_id, hash)
) STRICT, WITHOUT ROWID;

CREATE TABLE git_language_lines (
    repo_id TEXT NOT NULL,
    hash TEXT NOT NULL,
    language TEXT NOT NULL,
    added INTEGER NOT NULL,
    removed INTEGER NOT NULL,
    PRIMARY KEY (repo_id, hash, language),
    FOREIGN KEY (repo_id, hash) REFERENCES git_commits(repo_id, hash) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE git_pr_members (
    repo_id TEXT NOT NULL,
    hash TEXT NOT NULL,
    member TEXT NOT NULL,
    PRIMARY KEY (repo_id, hash, member),
    FOREIGN KEY (repo_id, hash) REFERENCES git_commits(repo_id, hash) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
