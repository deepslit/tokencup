"""Run the headless Windows CPU benchmark against disposable SQLite backups."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

DAY = 86_400_000
BENCH_TEST = "sync::real_cpu_bench::real_cpu"


def backup(source, destination):
    with closing(sqlite3.connect(source.resolve().as_uri() + "?mode=ro", uri=True)) as read:
        with closing(sqlite3.connect(destination)) as write:
            read.backup(write)


def workload(db, seconds, rate_multiplier=1):
    end, = db.execute(
        "SELECT MAX(ts_ms) FROM events WHERE imported=0 AND harness IN ('claude','codex')"
    ).fetchone()
    fixture = {}
    older_slots = 0
    for harness, running in (("claude", 4), ("codex", 7)):
        counts = db.execute(
            """
            WITH sessions AS (
                SELECT session_id, MAX(ts_ms) AS last_ms,
                       SUM(ts_ms > :cutoff) AS recent
                FROM events WHERE imported=0 AND harness=:harness
                GROUP BY session_id
                ORDER BY recent DESC, last_ms DESC LIMIT :running
            )
            SELECT recent, CASE WHEN recent > 0 THEN recent ELSE (
                SELECT COUNT(*) FROM events
                WHERE imported=0 AND harness=:harness AND session_id=sessions.session_id
                  AND ts_ms > sessions.last_ms - :hour
            ) END
            FROM sessions ORDER BY recent DESC, last_ms DESC
            """,
            dict(harness=harness, cutoff=end - DAY // 24, hour=DAY // 24, running=running),
        ).fetchall()
        schedules = []
        for index, (recent, events) in enumerate(counts):
            older_slots += recent == 0
            interval = max(1, 3_600_000 // (events * rate_multiplier))
            # Keep all observed running slots warm and stagger subsequent appends.
            offset = interval * (index + 1) // (len(counts) + 1)
            schedules.append([0] + list(range(max(1, offset), seconds * 1000, interval)))
        fixture[harness] = schedules
    fixture.update(rollouts=[], archived=[])
    for key, size in db.execute("SELECT key, byte_offset FROM cursors WHERE key LIKE 'codex:%'"):
        key = key.lower().replace("\\", "/")
        if not key.endswith(".jsonl") or "rollout-" not in key or not size:
            continue
        if "/archived_sessions/" in key:
            fixture["archived"].append(size)
        elif "/sessions/" in key:
            fixture["rollouts"].append(size)
    return fixture, older_slots


def reset_quota(db):
    with db:
        for table in ("quota_rate_rises", "quota_rate_pools", "quota_rate_evidence"):
            if db.execute("SELECT 1 FROM sqlite_schema WHERE name=?", (table,)).fetchone():
                db.execute("DELETE FROM " + table)
        db.execute("DELETE FROM kv WHERE key='quota_rate:cursor'")

def isolate(db):
    """Keep the disposable copy from reaching account secrets or external projects."""
    with db:
        db.execute(
            "UPDATE kv SET value=json_set(value, '$.sync', NULL, '$.git', NULL) "
            "WHERE key='settings'"
        )
        db.execute("DELETE FROM kv WHERE key='providers:manual'")
        db.execute("UPDATE cwd_map SET missing=0 WHERE missing")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--seconds", type=int, default=120)
    parser.add_argument("--rate-multiplier", type=int, default=1)
    parser.add_argument("--history", action="store_true")
    parser.add_argument("--backtest", action="store_true")
    parser.add_argument("--no-appends", action="store_true")
    parser.add_argument("--binary", type=Path)
    args = parser.parse_args()
    if args.rate_multiplier < 1:
        parser.error("--rate-multiplier must be positive")
    with tempfile.TemporaryDirectory(prefix="quota-bench-", dir=args.source.resolve().parent.parent) as temp:
        directory = Path(temp)
        target = directory / "bench.db"
        backup(args.source, target)
        if args.backtest:
            env = dict(os.environ, CARGO_NET_OFFLINE="true", TOKENCUP_B90_COPY=str(target))
            command = ([str(args.binary), "quota_share::tests::rate_backtest"] if args.binary else
                       ["cargo", "test", "--quiet", "--offline", "--release", "-p", "tokencup-insights",
                        "--lib", "quota_share::tests::rate_backtest", "--"])
            return subprocess.run(command + ["--exact", "--ignored", "--nocapture", "--test-threads=1"],
                                  env=env, check=False).returncode
        with closing(sqlite3.connect(target)) as db:
            isolate(db)
            fixture, older_slots = workload(db, args.seconds, args.rate_multiplier)
            print("Fixture sessions", len(fixture["claude"]), len(fixture["codex"]),
                  "rollouts", len(fixture["rollouts"]), len(fixture["archived"]),
                  "older rate slots", older_slots, flush=True)
            if args.history:
                reset_quota(db)
        manifest = directory / "workload.json"
        manifest.write_text(json.dumps(fixture), encoding="utf-8")
        env = dict(os.environ, CARGO_NET_OFFLINE="true", TOKENCUP_B85_COPY=str(target),
                   TOKENCUP_B85_WORKLOAD=str(manifest), TOKENCUP_B85_SECONDS=str(args.seconds))
        if args.no_appends:
            env["TOKENCUP_B85_NO_APPENDS"] = "1"
        command = ([str(args.binary)] if args.binary else
                   ["cargo", "test", "--offline", "--release", "-p", "tokencup-desktop", "--lib", BENCH_TEST, "--"])
        if args.binary:
            command += [BENCH_TEST]
        command += ["--exact", "--ignored", "--nocapture", "--test-threads=1"]
        status = subprocess.run(command, env=env, check=False).returncode
        if args.history and status == 0:
            with closing(sqlite3.connect(target.as_uri() + "?mode=ro", uri=True)) as db:
                row = db.execute(
                    "SELECT value FROM kv WHERE key='quota_rate:cursor'"
                ).fetchone()
                cursor = json.loads(row[0]) if row else {}
                position = cursor.get("position")
                if position:
                    count, = db.execute(
                        "SELECT COUNT(*) FROM quota_snapshots "
                        "WHERE (fetched_ms,id)<=(?,?) AND id<=?" if not cursor["live"] else
                        "SELECT COUNT(*) FROM quota_snapshots WHERE id<=?",
                        (*position, cursor["head"]) if not cursor["live"] else (position[1],),
                    ).fetchone()
                    print("Chronological snapshots reached", count, flush=True)
                pending, = db.execute(
                    "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name GLOB 'quota_share_*'"
                ).fetchone()
                print("Legacy quota tables remaining", pending, flush=True)
        return status


if __name__ == "__main__":
    try:
        status = main()
    except (OSError, sqlite3.Error, ValueError):
        raise SystemExit("Could not prepare or run the disposable benchmark") from None
    raise SystemExit(status)
