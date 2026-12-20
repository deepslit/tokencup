#!/usr/bin/env python3
"""
Deterministic synthetic Codex rollout & SQLite fixture generator for TokenCup.

Modes:
  1. `acceptance`: Generates the fixed Section 03 acceptance dataset:
       - Root task R ("制作样片", $60.00 / 300 req on gpt-5.4)
       - 5 direct children inheriting title "制作样片":
           A 动效 ($30.00 / 150 req), B 审片 ($6.00 / 30 req),
           C 原画 ($2.00 / 10 req),  D 场景 ($1.50 / 8 req),
           E 道具 ($0.50 / 2 req)
       - 2 unattributed Guardian review sessions (3 req each on bundled unpriced
         `codex-auto-review`)
       - Optional `--with-same-title-s` ($7.00 / 35 req independent root task S)
       - Optional `--move-one-r-event-prev-day` (moves 1 $0.20 event of R to Day - 1)
  2. `benchmark`: Fixed-seed generator producing >= 10,000 sessions and >= 100,000
     billable events across multi-level subagent trees, standalone tasks, and
     Guardian reviews.

Never reads real user logs, databases, or credentials.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import random
import sqlite3
import tempfile
import time
from pathlib import Path
from typing import Any


def iso_utc(epoch_ms: int) -> str:
    t = dt.datetime.fromtimestamp(epoch_ms / 1000.0, tz=dt.timezone.utc)
    ms = epoch_ms % 1000
    return t.strftime("%Y-%m-%dT%H:%M:%S") + (f".{ms:03d}Z" if ms else "Z")


def resolve_project_base(out_dir: Path, project_base: Path | None) -> Path:
    if project_base is not None:
        return project_base.resolve()
    resolved_out = out_dir.resolve()
    sys_tmp = Path(tempfile.gettempdir()).resolve()
    # TokenCup's ProjectResolver intentionally excludes std::env::temp_dir() (`/tmp`),
    # so if `--out` is under `/tmp`, default project paths to `/var/tmp/tokencup-synthetic/<name>`
    # (or `/synthetic/...` fallback) so projects resolve identically to real workspaces.
    if resolved_out == sys_tmp or sys_tmp in resolved_out.parents:
        fallback_base = Path.cwd().parent / ".tokencup-synthetic"
        return (fallback_base / resolved_out.name).resolve()
    return resolved_out / "workspace_project"


def age_sqlite_file(db_path: Path) -> None:
    """Backdate closed SQLite mtime by 5s so TokenCup's 2s CLOSED_QUIET check admits it immediately."""
    past = time.time() - 5.0
    os.utime(db_path, (past, past))


def write_rollout(
    codex_home: Path,
    *,
    thread_id: str,
    cwd: str,
    title: str,
    model: str,
    effort: str | None,
    source: Any,
    started_ms: int,
    requests: int,
    fresh_input_per_req: int,
    cached_input_per_req: int,
    output_per_req: int,
    reasoning_per_req: int = 0,
    parent_thread_id: str | None = None,
    agent_role: str | None = None,
    agent_path: str | None = None,
    thread_source: str | None = None,
    first_event_override_ms: int | None = None,
    git_branch: str = "main",
) -> Path:
    t0 = dt.datetime.fromtimestamp(started_ms / 1000.0, tz=dt.timezone.utc)
    day_dir = (
        codex_home
        / "sessions"
        / f"{t0.year:04d}"
        / f"{t0.month:02d}"
        / f"{t0.day:02d}"
    )
    day_dir.mkdir(parents=True, exist_ok=True)
    stamp = t0.strftime("%Y-%m-%dT%H-%M-%S")
    rollout_path = day_dir / f"rollout-{stamp}-{thread_id}.jsonl"

    meta_payload: dict[str, Any] = {
        "id": thread_id,
        "cwd": cwd,
        "timestamp": iso_utc(started_ms),
        "git": {"branch": git_branch},
        "source": source,
    }
    if parent_thread_id is not None:
        meta_payload["parent_thread_id"] = parent_thread_id
    if agent_role is not None:
        meta_payload["agent_role"] = agent_role
    if agent_path is not None:
        meta_payload["agent_path"] = agent_path
    if thread_source is not None:
        meta_payload["thread_source"] = thread_source

    lines: list[str] = [
        json.dumps(
            {
                "timestamp": iso_utc(started_ms),
                "type": "session_meta",
                "payload": meta_payload,
            },
            ensure_ascii=False,
        ),
        json.dumps(
            {
                "timestamp": iso_utc(started_ms + 100),
                "type": "event_msg",
                "payload": {"type": "user_message", "message": title},
            },
            ensure_ascii=False,
        ),
    ]

    turn_ctx: dict[str, Any] = {
        "model": model,
        "cwd": cwd,
        "turn_id": "turn-1",
    }
    if effort is not None:
        turn_ctx["reasoning_effort"] = effort
    lines.append(
        json.dumps(
            {
                "timestamp": iso_utc(started_ms + 200),
                "type": "turn_context",
                "payload": turn_ctx,
            },
            ensure_ascii=False,
        )
    )

    cum_in = 0
    cum_cached = 0
    cum_out = 0
    cum_reason = 0
    raw_in = fresh_input_per_req + cached_input_per_req

    for idx in range(requests):
        ev_ms = (
            first_event_override_ms
            if (idx == 0 and first_event_override_ms is not None)
            else started_ms + 1_000 + idx * 1_000
        )
        cum_in += raw_in
        cum_cached += cached_input_per_req
        cum_out += output_per_req
        cum_reason += reasoning_per_req
        info: dict[str, Any] = {
            "model": model,
            "total_token_usage": {
                "input_tokens": cum_in,
                "cached_input_tokens": cum_cached,
                "output_tokens": cum_out,
                "reasoning_output_tokens": cum_reason,
                "total_tokens": cum_in + cum_out,
            },
            "last_token_usage": {
                "input_tokens": raw_in,
                "cached_input_tokens": cached_input_per_req,
                "output_tokens": output_per_req,
                "reasoning_output_tokens": reasoning_per_req,
                "total_tokens": raw_in + output_per_req,
            },
        }
        if effort is not None:
            info["reasoning_effort"] = effort
        lines.append(
            json.dumps(
                {
                    "timestamp": iso_utc(ev_ms),
                    "ordinal": idx + 1,
                    "type": "event_msg",
                    "payload": {"type": "token_count", "info": info},
                },
                ensure_ascii=False,
            )
        )

    rollout_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return rollout_path


def generate_acceptance(
    out_dir: Path,
    *,
    project_base: Path | None = None,
    with_same_title_s: bool = False,
    move_one_r_event_prev_day: bool = False,
) -> dict[str, Any]:
    out_dir.mkdir(parents=True, exist_ok=True)
    pbase = resolve_project_base(out_dir, project_base)
    cwd_path = (pbase / "sample-film").resolve()
    cwd_path.mkdir(parents=True, exist_ok=True)
    (cwd_path / ".git").mkdir(exist_ok=True)
    cwd = str(cwd_path)

    # 2026-12-15 10:00:00 UTC
    base_ms = int(dt.datetime(2026, 12, 15, 10, 0, 0, tzinfo=dt.timezone.utc).timestamp() * 1000)
    prev_day_ms = base_ms - 24 * 3600 * 1000

    root_id = "019b0000-0000-7000-8000-00000000000r"
    # On bundled gpt-5.4 (input=$2.50/1M, output=$15.00/1M):
    #   20,000 fresh input + 10,000 output = $0.05 + $0.15 = $0.20 / request
    write_rollout(
        out_dir,
        thread_id=root_id,
        cwd=cwd,
        title="制作样片",
        model="gpt-5.4",
        effort="high",
        source="cli",
        thread_source="user",
        started_ms=base_ms,
        requests=300,
        fresh_input_per_req=20_000,
        cached_input_per_req=0,
        output_per_req=10_000,
        reasoning_per_req=4_000,
        first_event_override_ms=prev_day_ms if move_one_r_event_prev_day else None,
    )

    children_spec = [
        # (id, role, path, effort, requests, fresh_in, out_tok)
        ("019b0000-0000-7000-8000-00000000000a", "动效", "/root/motion", "xhigh", 150, 20_000, 10_000),  # $30.00
        ("019b0000-0000-7000-8000-00000000000b", "审片", "/root/director_cut", "high", 30, 20_000, 10_000),  # $6.00
        ("019b0000-0000-7000-8000-00000000000c", "原画", "/root/keyframe", "medium", 10, 20_000, 10_000),  # $2.00
        ("019b0000-0000-7000-8000-00000000000d", "场景", "/root/scene", "medium", 8, 15_000, 10_000),  # $0.1875 * 8 = $1.50
        ("019b0000-0000-7000-8000-00000000000e", "道具", "/root/props", "low", 2, 40_000, 10_000),  # $0.25 * 2 = $0.50
    ]

    for idx, (cid, role, apath, eff, reqs, fin, out_tok) in enumerate(children_spec, start=1):
        write_rollout(
            out_dir,
            thread_id=cid,
            cwd=cwd,
            title="制作样片",  # inherits parent's title
            model="gpt-5.4",
            effort=eff,
            source={
                "subagent": {
                    "thread_spawn": {
                        "parent_thread_id": root_id,
                        "depth": 1,
                        "agent_path": apath,
                        "agent_role": role,
                    }
                }
            },
            parent_thread_id=root_id,
            agent_role=role,
            agent_path=apath,
            thread_source="subagent",
            started_ms=base_ms + idx * 30_000,
            requests=reqs,
            fresh_input_per_req=fin,
            cached_input_per_req=0,
            output_per_req=out_tok,
            reasoning_per_req=2_000,
        )

    # Two unattributed Guardian review sessions (3 requests each, bundled unpriced `codex-auto-review`)
    write_rollout(
        out_dir,
        thread_id="019b0000-0000-7000-8000-0000000000g1",
        cwd=cwd,
        title="Guardian review",
        model="codex-auto-review",
        effort="low",
        source={"subagent": {"other": "guardian"}},
        thread_source="guardian_review",
        started_ms=base_ms + 90_000,
        requests=3,
        fresh_input_per_req=4_000,
        cached_input_per_req=0,
        output_per_req=500,
    )
    write_rollout(
        out_dir,
        thread_id="019b0000-0000-7000-8000-0000000000g2",
        cwd=cwd,
        title="制作样片",  # legacy Guardian inheriting prompt title without parent_thread_id
        model="codex-auto-review",
        effort="low",
        source={"internal": "guardian"},
        thread_source="guardian_review",
        started_ms=base_ms + 140_000,
        requests=3,
        fresh_input_per_req=4_000,
        cached_input_per_req=0,
        output_per_req=500,
    )

    if with_same_title_s:
        write_rollout(
            out_dir,
            thread_id="019b0000-0000-7000-8000-00000000000s",
            cwd=cwd,
            title="制作样片",
            model="gpt-5.4",
            effort="high",
            source="cli",
            thread_source="user",
            started_ms=base_ms + 45_000,
            requests=35,  # 35 * $0.20 = $7.00
            fresh_input_per_req=20_000,
            cached_input_per_req=0,
            output_per_req=10_000,
        )

    # Also emit realistic Codex state_10.sqlite metadata
    db_path = out_dir / "state_10.sqlite"
    if db_path.exists():
        db_path.unlink()
    conn = sqlite3.connect(db_path)
    conn.executescript(
        """
        CREATE TABLE threads (
            id TEXT PRIMARY KEY,
            name TEXT,
            title TEXT,
            source TEXT,
            agent_role TEXT,
            agent_path TEXT,
            thread_source TEXT,
            reasoning_effort TEXT,
            updated_at_ms INTEGER
        );
        CREATE TABLE thread_spawn_edges (
            parent_thread_id TEXT NOT NULL,
            child_thread_id TEXT NOT NULL PRIMARY KEY,
            status TEXT NOT NULL
        );
        """
    )
    for cid, role, apath, eff, _, _, _ in children_spec:
        conn.execute(
            "INSERT INTO thread_spawn_edges VALUES (?, ?, 'closed')",
            (root_id, cid),
        )
        conn.execute(
            "INSERT INTO threads VALUES (?, NULL, ?, ?, ?, ?, 'subagent', ?, ?)",
            (
                cid,
                "制作样片",
                json.dumps(
                    {
                        "subagent": {
                            "thread_spawn": {
                                "parent_thread_id": root_id,
                                "depth": 1,
                                "agent_path": apath,
                                "agent_role": role,
                            }
                        }
                    }
                ),
                role,
                apath,
                eff,
                base_ms + 500_000,
            ),
        )
    conn.commit()
    conn.close()
    age_sqlite_file(db_path)
    return {
        "codex_home": str(out_dir),
        "project_cwd": cwd,
        "base_ms": base_ms,
        "with_same_title_s": with_same_title_s,
        "move_one_r_event_prev_day": move_one_r_event_prev_day,
    }


def generate_benchmark(
    out_dir: Path,
    *,
    project_base: Path | None = None,
    seed: int = 20261219,
    total_sessions: int = 10_000,
    total_events: int = 100_000,
) -> dict[str, Any]:
    assert total_sessions >= 10, "total_sessions must be >= 10"
    assert total_events >= total_sessions, "total_events must be >= total_sessions"
    rng = random.Random(seed)
    out_dir.mkdir(parents=True, exist_ok=True)
    pbase = resolve_project_base(out_dir, project_base)

    projects = []
    for p in range(10):
        p_dir = (pbase / "bench_repos" / f"project-{p:02d}").resolve()
        p_dir.mkdir(parents=True, exist_ok=True)
        (p_dir / ".git").mkdir(exist_ok=True)
        projects.append(str(p_dir))

    roles = ["动效", "审片", "原画", "场景", "道具", "检索", "验证", None]
    models = ["gpt-5.4", "gpt-5.4-mini", "gpt-5.3-codex", "o3"]
    efforts = ["low", "medium", "high", "xhigh"]
    base_ms = int(dt.datetime(2026, 12, 1, 0, 0, 0, tzinfo=dt.timezone.utc).timestamp() * 1000)

    # Partition total_events across total_sessions deterministically (every session >= 1 event)
    counts = [1] * total_sessions
    remaining = total_events - total_sessions
    for _ in range(remaining):
        counts[rng.randrange(total_sessions)] += 1

    idx = 0
    root_tasks = 0
    guardian_sessions = 0
    while idx < total_sessions:
        proj = projects[rng.randrange(len(projects))]
        day_offset = rng.randrange(18) * 86_400_000 + rng.randrange(80_000_000)
        t_start = base_ms + day_offset
        rem = total_sessions - idx

        roll = rng.random()
        if roll < 0.10 or rem == 1:
            # Independent Guardian review or standalone session
            is_guard = roll < 0.05
            sid = f"019b{seed & 0xffff:04x}-{idx:04x}-7000-8000-{idx:012x}"
            write_rollout(
                out_dir,
                thread_id=sid,
                cwd=proj,
                title="Guardian review" if is_guard else f"任务 #{idx}",
                model="codex-auto-review" if is_guard else rng.choice(models),
                effort=rng.choice(efforts),
                source={"subagent": {"other": "guardian"}} if is_guard else "cli",
                thread_source="guardian_review" if is_guard else "user",
                started_ms=t_start,
                requests=counts[idx],
                fresh_input_per_req=4_000,
                cached_input_per_req=2_000,
                output_per_req=800,
            )
            if is_guard:
                guardian_sessions += 1
            root_tasks += 1
            idx += 1
        else:
            # Root task with 1..min(5, rem-1) descendants (including 2nd-level grandchildren)
            k = min(rem - 1, rng.randint(1, 5))
            root_id = f"019b{seed & 0xffff:04x}-{idx:04x}-7000-8000-{idx:012x}"
            title = f"制作任务批次 #{root_tasks}"
            write_rollout(
                out_dir,
                thread_id=root_id,
                cwd=proj,
                title=title,
                model=rng.choice(models),
                effort=rng.choice(efforts),
                source="cli",
                thread_source="user",
                started_ms=t_start,
                requests=counts[idx],
                fresh_input_per_req=8_000,
                cached_input_per_req=4_000,
                output_per_req=1_500,
            )
            root_tasks += 1
            idx += 1
            first_child_id: str | None = None
            for c in range(k):
                cid = f"019b{seed & 0xffff:04x}-{idx:04x}-7000-8000-{idx:012x}"
                parent = first_child_id if (c == k - 1 and k >= 3 and first_child_id) else root_id
                depth = 2 if parent != root_id else 1
                role = rng.choice(roles)
                spawn: dict[str, Any] = {"parent_thread_id": parent, "depth": depth}
                if role:
                    spawn["agent_role"] = role
                    spawn["agent_path"] = f"/root/worker_{c}"
                write_rollout(
                    out_dir,
                    thread_id=cid,
                    cwd=proj,
                    title=title,
                    model=rng.choice(models),
                    effort=rng.choice(efforts),
                    source={"subagent": {"thread_spawn": spawn}},
                    parent_thread_id=parent,
                    agent_role=role,
                    thread_source="subagent",
                    started_ms=t_start + (c + 1) * 5_000,
                    requests=counts[idx],
                    fresh_input_per_req=6_000,
                    cached_input_per_req=3_000,
                    output_per_req=1_200,
                )
                if first_child_id is None:
                    first_child_id = cid
                idx += 1

    summary = {
        "seed": seed,
        "codex_home": str(out_dir),
        "project_base": str(pbase),
        "total_sessions": total_sessions,
        "total_events": sum(counts),
        "root_items": root_tasks,
        "guardian_sessions": guardian_sessions,
        "projects": len(projects),
    }
    (out_dir / "manifest.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    return summary



def generate_large_project_2001(
    out_dir: Path,
    *,
    project_base: Path | None = None,
) -> dict[str, Any]:
    """
    Generate the TC-001-R02 >2,000-session single-project fixture:
      - R1..R2001 in the same project and time range, ordered newest (R1) to oldest (R2001),
        each 1 request on gpt-5.4 costing exactly $1.00 (100k input * $2.50/1M + 50k output * $15.00/1M).
      - One earlier child session attached to oldest R2001, also $1.00 and 1 request,
        with agent_role = "unique-marker".
    Ground truth: 2,001 root tasks, 2,002 raw sessions, 2,002 requests, $2,002.00 total.
    """
    out_dir.mkdir(parents=True, exist_ok=True)
    pbase = resolve_project_base(out_dir, project_base)
    proj_dir = (pbase / "tokencup_large_2001").resolve()
    proj_dir.mkdir(parents=True, exist_ok=True)
    (proj_dir / ".git").mkdir(exist_ok=True)
    cwd = str(proj_dir)

    # Anchor inside [2026-12-10T00:00:00Z, 2026-12-16T00:00:00Z)
    newest_ms = int(dt.datetime(2026, 12, 15, 20, 0, 0, tzinfo=dt.timezone.utc).timestamp() * 1000)
    step_ms = 60_000  # 1 minute spacing -> 2001 minutes (~33.3 hours)

    r2001_id = "019b2001-07d1-7000-8000-000000002001"
    r2001_start_ms = newest_ms - 2000 * step_ms

    for i in range(1, 2002):
        sid = f"019b2001-{i:04x}-7000-8000-{i:012d}"
        t_start = newest_ms - (i - 1) * step_ms
        write_rollout(
            out_dir,
            thread_id=sid,
            cwd=cwd,
            title=f"Root Task R{i}",
            model="gpt-5.4",
            effort="medium",
            source="cli",
            thread_source="user",
            started_ms=t_start,
            requests=1,
            fresh_input_per_req=100_000,
            cached_input_per_req=0,
            output_per_req=50_000,
        )

    child_id = "019b2001-9999-7000-8000-000000child1"
    child_start_ms = r2001_start_ms - 30_000
    write_rollout(
        out_dir,
        thread_id=child_id,
        cwd=cwd,
        title="Root Task R2001",
        model="gpt-5.4",
        effort="high",
        source={
            "subagent": {
                "thread_spawn": {
                    "parent_thread_id": r2001_id,
                    "depth": 1,
                    "agent_role": "unique-marker",
                    "agent_path": "/root/unique-marker",
                }
            }
        },
        parent_thread_id=r2001_id,
        agent_role="unique-marker",
        agent_path="/root/unique-marker",
        thread_source="subagent",
        started_ms=child_start_ms,
        requests=1,
        fresh_input_per_req=100_000,
        cached_input_per_req=0,
        output_per_req=50_000,
    )

    summary = {
        "mode": "large-project-2001",
        "codex_home": str(out_dir),
        "project_cwd": cwd,
        "from_ms": int(dt.datetime(2026, 12, 10, 0, 0, 0, tzinfo=dt.timezone.utc).timestamp() * 1000),
        "to_ms": int(dt.datetime(2026, 12, 16, 0, 0, 0, tzinfo=dt.timezone.utc).timestamp() * 1000),
        "expected_root_tasks": 2001,
        "expected_raw_sessions": 2002,
        "expected_requests": 2002,
        "expected_cost_usd": 2002.0,
        "oldest_root_id": r2001_id,
        "unique_child_id": child_id,
    }
    (out_dir / "manifest.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    return summary


def main() -> None:
    ap = argparse.ArgumentParser(description="Synthetic Codex data generator for TokenCup")
    ap.add_argument("--mode", choices=["acceptance", "benchmark", "large-project-2001"], required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--project-base", type=Path, default=None)
    ap.add_argument("--with-same-title-s", action="store_true")
    ap.add_argument("--move-one-r-event-prev-day", action="store_true")
    ap.add_argument("--seed", type=int, default=20261219)
    ap.add_argument("--sessions", type=int, default=10_000)
    ap.add_argument("--events", type=int, default=100_000)
    args = ap.parse_args()

    if args.mode == "acceptance":
        info = generate_acceptance(
            args.out,
            project_base=args.project_base,
            with_same_title_s=args.with_same_title_s,
            move_one_r_event_prev_day=args.move_one_r_event_prev_day,
        )
    elif args.mode == "large-project-2001":
        info = generate_large_project_2001(
            args.out,
            project_base=args.project_base,
        )
    else:
        info = generate_benchmark(
            args.out,
            project_base=args.project_base,
            seed=args.seed,
            total_sessions=args.sessions,
            total_events=args.events,
        )
    print(json.dumps(info, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
