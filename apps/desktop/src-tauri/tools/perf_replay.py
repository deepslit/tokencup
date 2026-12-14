"""Capture a local frontend performance replay from a read-only SQLite backup."""

import os
import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path
from tempfile import TemporaryDirectory


def main():
    worktree = Path(__file__).resolve().parents[4]
    git_dir = subprocess.check_output(
        ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
        cwd=worktree,
        encoding="utf-8",
    ).strip()
    project = Path(git_dir).resolve().parent
    dev = project / ".dev"
    output = dev / "perf" / "replay.json"
    subprocess.run(
        ["git", "check-ignore", "-q", "--", ".dev/perf/replay.json"],
        cwd=project,
        check=True,
    )
    if output.parent.resolve() != output.parent or dev.resolve() != dev:
        raise SystemExit("Replay directory must be inside the project's .dev directory")

    live = dev / "data" / "tokencup.db"
    if not live.is_file():
        live = live.with_name("ccpulse.db")
    with TemporaryDirectory(prefix="b53-replay-", dir=dev) as temp:
        snapshot = Path(temp) / "snapshot.db"
        source_uri = live.as_uri() + "?mode=ro"
        with closing(sqlite3.connect(source_uri, uri=True)) as source, closing(
            sqlite3.connect(snapshot)
        ) as backup:
            source.backup(backup)
        # One shared build dir for all worktrees (docs/DEV-ENVIRONMENT.md); never a per-tool copy.
        target = dev / "target-workers"
        env = dict(os.environ, TOKENCUP_REPLAY_TEMP=temp, CARGO_TARGET_DIR=str(target))
        subprocess.run(
            [
                "cargo", "test", "--offline", "--release", "-p", "tokencup-desktop",
                "--lib", "perf_replay::export", "--", "--exact", "--ignored", "--nocapture",
            ],
            cwd=worktree,
            env=env,
            check=True,
        )


if __name__ == "__main__":
    main()
