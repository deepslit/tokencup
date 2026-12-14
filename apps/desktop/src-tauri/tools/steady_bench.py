"""Run the headless Windows release test on disposable copies under .dev.

Build the test binary with cargo test --release --offline -p tokencup-desktop
--lib --no-run. Set the assets path through TAURI_CONFIG if needed. Pass the
test binary, .dev/data/tokencup.db and the Claude projects directory below.
Use --pre-b60 only with a schema-12 build and --two-files to isolate tail work.
The default copies the full Claude tree so unchanged-file costs are included.
"""

import argparse
from contextlib import closing
import json
import math
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile


def reconcile(database, pre_b60):
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as copy:
        fields = "input", "output", "cache_read", "cache_write", "cache_write_1h", "reasoning"
        sums = ", ".join(f"SUM({field})" for field in fields)
        raw = copy.execute(f"SELECT COUNT(*), SUM(is_error), {sums}, TOTAL(cost_usd) FROM events").fetchone()
        hourly = copy.execute(f"SELECT SUM(requests), SUM(errors), {sums}, TOTAL(cost_usd) FROM read_hours").fetchone()
        if raw[:-1] != hourly[:-1] or not math.isclose(raw[-1], hourly[-1], rel_tol=1e-10, abs_tol=1e-6):
            raise ValueError("retained usage differs from hourly reads")
        if not pre_b60:
            raw = copy.execute(
                "SELECT error_kind, COUNT(*) FROM events WHERE error_kind IS NOT NULL GROUP BY 1 ORDER BY 1"
            ).fetchall()
            hourly = copy.execute(
                "SELECT error_kind, SUM(requests) FROM read_error_hours GROUP BY 1 ORDER BY 1"
            ).fetchall()
            if raw != hourly:
                raise ValueError("retained error kinds differ from hourly reads")
        print("Retained usage reconciles with hourly reads", flush=True)


def run(args):
    database = args.database.resolve(strict=True)
    # Preserve the spelling used by the collector's cursor keys. On Windows,
    # resolving a junction or a substituted drive can change that spelling.
    projects = args.projects.absolute()
    cursor_root = args.cursor_root or projects
    dev = next((parent for parent in database.parents if parent.name == ".dev"), None)
    if dev is None:
        raise ValueError("database must be under .dev")

    sources = []
    for path in projects.rglob("*.jsonl"):
        relative = path.relative_to(projects)
        if path.is_symlink() or any(
            (projects / parent).is_symlink() for parent in relative.parents if parent.parts
        ):
            continue
        if len(relative.parts) == 2 or (len(relative.parts) == 4 and relative.parts[2] == "subagents"):
            sources.append(path)
    active = sorted(
        (path for path in sources if path.parent.parent == projects and path.stat().st_size >= 20 * 2**20),
        key=lambda path: path.stat().st_mtime,
        reverse=True,
    )[:2]
    if len(active) != 2:
        raise ValueError("expected two recent main transcripts of at least 20 MiB each")
    if args.two_files:
        sources = active

    with tempfile.TemporaryDirectory(prefix="steady-bench-", dir=dev) as temp:
        root = Path(temp)
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as source:
            with closing(sqlite3.connect(str(root / "run.db"))) as backup:
                source.backup(backup)
                moved = 0
                for path in sources:
                    destination = root / "projects" / path.relative_to(projects)
                    destination.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(path, destination)
                    # Keep the persisted parser state so copying to a new path
                    # does not turn the first steady-state pass into an import.
                    moved += backup.execute(
                        "UPDATE cursors SET key = ? WHERE key = ?",
                        ("claude:" + str(destination), "claude:" + str(cursor_root / path.relative_to(projects))),
                    ).rowcount
                if moved != len(sources):
                    raise ValueError("the snapshot must have a cursor for each copied transcript")
                # Project resolution already ran on the source DB. Keep
                # maintenance inside the copies during the benchmark.
                backup.execute("UPDATE cwd_map SET missing = 0 WHERE missing")
                if args.pre_b60:
                    # The older code does not read the additive B60 tables.
                    backup.execute("DROP TRIGGER IF EXISTS read_error_kind_update")
                    backup.execute("PRAGMA user_version = 12")
                    for key, raw in backup.execute(
                        "SELECT key, parser_state FROM cursors WHERE key >= 'claude:' AND key < 'claude;'"
                    ).fetchall():
                        if raw is None:
                            continue
                        cursor = json.loads(raw)
                        for field in ("capture", "effort", "last_prompt_id", "last_model", "last_answer"):
                            cursor.pop(field, None)
                        for response in cursor.get("responses", {}).values():
                            if response.get("event"):
                                response["event"].pop("capture", None)
                        backup.execute(
                            "UPDATE cursors SET parser_state = ? WHERE key = ?",
                            (json.dumps(cursor, ensure_ascii=False, separators=(",", ":")), key),
                        )
                if args.phase == "replay":
                    backup.execute(
                        "UPDATE kv SET value = ? WHERE key = 'sync.parser_version.claude'",
                        ('{"version":1,"replay_pending":false,"replay_parsed":false}',),
                    )
                backup.commit()
        (root / "active.txt").write_text(
            "".join(f"{path.relative_to(projects)}\n" for path in active), encoding="utf-8"
        )
        print(f"Copied {len(sources)} transcripts", flush=True)
        environment = dict(
            os.environ, TOKENCUP_B65_BENCH_DIR=str(root), TOKENCUP_B65_PHASE=args.phase,
            TOKENCUP_B65_SECONDS=str(args.seconds),
        )
        result = subprocess.call(
            [str(args.executable.resolve(strict=True)), "steady_cpu_memory", "--ignored", "--nocapture"],
            env=environment,
        )
        if result == 0:
            reconcile(root / "run.db", args.pre_b60)
        return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("database", type=Path)
    parser.add_argument("projects", type=Path)
    parser.add_argument("phase", choices=["sync", "dashboard", "replay"])
    parser.add_argument("--seconds", type=int, default=60)
    parser.add_argument("--pre-b60", action="store_true")
    parser.add_argument("--two-files", action="store_true")
    parser.add_argument("--cursor-root", type=Path, help="original projects path when the inputs are already copies")
    try:
        raise SystemExit(run(parser.parse_args()))
    except (OSError, sqlite3.Error, ValueError):
        raise SystemExit("Could not prepare benchmark copies or run the headless test")
