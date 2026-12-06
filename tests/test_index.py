import io
import json
import sqlite3
import tempfile
import unittest
from argparse import Namespace
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from trail import index


def moment(offset):
    return "2026-10-01T12:00:%02d.000Z" % offset


def codex(kind, payload, time):
    return {"timestamp": moment(time), "type": kind, "payload": payload}


def row(kind, **values):
    return dict(type=kind, **values)


def receipt(thread, turn, response, time):
    return codex(
        "token_usage_record",
        dict(
            thread_id=thread,
            turn_id=turn,
            root_turn_id=turn,
            response_id=response,
            model="gpt-6.2-sol",
            usage=dict(
                input_tokens=15,
                cached_input_tokens=4,
                cache_write_input_tokens=1,
                output_tokens=7,
                reasoning_output_tokens=3,
            ),
        ),
        time,
    )


def native(thread="t", turn="turn", offset=0):
    return [
        codex("session_meta", dict(id=thread), offset),
        codex("turn_context", dict(turn_id=turn, model="gpt-6.2-sol"), offset),
        codex(
            "event_msg",
            row("user_message", message="Please test this feature"),
            offset + 1,
        ),
        codex(
            "response_item",
            row("message", role="user", content="Please test this feature"),
            offset + 1,
        ),
        codex(
            "response_item",
            row("function_call", call_id="c", name="test", arguments="TOOL-ARG-SECRET"),
            offset + 2,
        ),
        codex(
            "response_item",
            row("function_call_output", call_id="c", output="TOOL-OUTPUT-SECRET"),
            offset + 3,
        ),
        codex(
            "event_msg",
            row(
                "token_count",
                info=dict(
                    total_token_usage=dict(
                        input_tokens=15, cached_input_tokens=5, output_tokens=7
                    )
                ),
            ),
            offset + 3,
        ),
        receipt(thread, turn, "r" + thread, offset + 3),
        codex(
            "response_item",
            row(
                "message", role="assistant", phase="commentary", content="intermediate"
            ),
            offset + 4,
        ),
        codex(
            "response_item",
            row(
                "message",
                role="assistant",
                phase="final_answer",
                content="Verified result.",
            ),
            offset + 5,
        ),
    ]


class IndexTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.db = index.open_db(self.root / "db.sqlite3")
        self.addCleanup(self.db.close)

    def write(self, filename, rows, mode="w"):
        p = self.root / filename
        with p.open(mode, encoding="utf8") as f:
            for x in rows:
                f.write(json.dumps(x) + "\n")
        return p

    def read(self, table):
        return list(self.db.execute("SELECT * FROM " + table))

    def sync(self, filename, rows, **options):
        path = self.write(filename, rows)
        index.sync_file(self.db, "codex", path, **options)
        return path

    def test_native_dedup_private_and_page(self):
        self.sync("main.jsonl", native(), keep_text=True)
        exchanges = self.read("trail_exchanges")
        self.assertEqual(len(exchanges), 1)
        ex = index.exchange_detail(self.db, exchanges[0]["id"], True)
        self.assertEqual(
            (ex["prompt"], ex["final"], ex["status"]),
            ("Please test this feature", "Verified result.", "completed"),
        )
        self.assertEqual(len(ex["usage"]), 1)
        self.assertEqual(
            tuple(
                ex["usage"][0][k]
                for k in ("input", "cache_read", "cache_write", "output", "reasoning")
            ),
            (10, 4, 1, 7, 3),
        )
        self.assertEqual(ex["tools"][0]["ended"] - ex["tools"][0]["started"], 1)
        self.assertNotIn("TOOL-", json.dumps(ex))
        self.sync("later.jsonl", native("t2", "turn2", 30))
        args = Namespace(limit=1, after=None, project=None, until=None, since=None)
        with redirect_stdout(io.StringIO()) as out:
            index.cmd_list(args, self.db)
        first = json.loads(out.getvalue())
        args.after = first["next"]
        with redirect_stdout(io.StringIO()) as out:
            index.cmd_list(args, self.db)
        second = json.loads(out.getvalue())
        self.assertIsNone(second["next"])
        self.assertNotEqual(first["exchanges"][0]["id"], second["exchanges"][0]["id"])
        d = index.daily(self.db, args)
        self.assertEqual(sum(x["calls"] for x in d["days"]), 2)
        self.assertNotIn("feature", json.dumps(d))
        self.assertEqual((self.root / "db.sqlite3").stat().st_mode & 0o777, 0o600)

    def test_incremental_tail_enrichment_rewrite_and_mirror(self):
        rows = native()
        path = self.sync("main.jsonl", rows[:4])
        with path.open("ab") as f:
            f.write(json.dumps(rows[4]).encode()[:40])
        index.sync_file(self.db, "codex", path)
        self.assertEqual(len(self.read("trail_tools")), 0)
        with path.open("ab") as f:
            f.write(json.dumps(rows[4]).encode()[40:] + b"\n")
        self.write(path.name, rows[5:], "a")
        status, bytes_read = index.sync_file(self.db, "codex", path)
        self.assertEqual(status, "appended")
        self.assertLess(bytes_read, path.stat().st_size)
        self.assertEqual(index.sync_file(self.db, "codex", path), ("unchanged", 0))
        self.sync("copy.jsonl", rows)
        self.assertEqual(len(self.read("trail_usage")), 1)
        index.sync_file(self.db, "codex", path, keep_text=True)
        self.assertEqual(
            index.exchange_detail(self.db, self.read("trail_exchanges")[0]["id"], True)[
                "final"
            ],
            "Verified result.",
        )
        self.write(path.name, native("replacement", "b"))
        index.sync_file(self.db, "codex", path)
        self.assertEqual(len(self.read("trail_usage")), 2)

    def test_claude_and_mail_content(self):
        def claude(typ, i, msg):
            return dict(
                type=typ, timestamp=moment(i), uuid=str(i), sessionId="sid", message=msg
            )

        usage = dict(
            input_tokens=5,
            cache_creation_input_tokens=6,
            cache_read_input_tokens=18,
            output_tokens=3,
            cache_creation=dict(
                ephemeral_5m_input_tokens=2, ephemeral_1h_input_tokens=4
            ),
        )
        rows = [
            claude("user", 1, dict(content="fix the bug")),
            claude(
                "assistant",
                2,
                dict(
                    id="r",
                    model="claude-x",
                    usage=usage,
                    content=[row("tool_use", id="x", name="Read", input="secret")],
                ),
            ),
            claude(
                "user",
                3,
                dict(content=[row("tool_result", tool_use_id="x", content="secret")]),
            ),
            claude(
                "assistant",
                4,
                dict(
                    id="r",
                    model="claude-x",
                    usage=dict(usage, output_tokens=5),
                    stop_reason="end_turn",
                    content=[row("text", text="done")],
                ),
            ),
            claude(
                "user", 5, dict(content="Subject: personal\nFrom: person@example.com")
            ),
            claude(
                "assistant",
                6,
                dict(
                    id="r2",
                    model="claude-x",
                    usage=usage,
                    stop_reason="end_turn",
                    content="secret message",
                ),
            ),
        ]
        path = self.write("claude.jsonl", rows)
        index.sync_file(self.db, "claude", path, keep_text=True)
        self.assertEqual(len(self.read("trail_exchanges")), 1)
        self.assertEqual(
            [
                (r["input"], r["cache_write_5m"], r["cache_write_1h"], r["output"])
                for r in self.read("trail_usage")
            ],
            [(5, 2, 4, 5)],
        )
        stored = " ".join(
            " ".join(str(v or "") for v in r)
            for r in self.read("exchanges") + self.read("tools") + self.read("sources")
        )
        self.assertNotIn("person@example.com", stored)
        self.assertNotIn("secret", stored)
        self.assertIn("fix the bug", stored)

    def test_fork_guard_worker_and_cumulative_reset(self):
        rows = native()
        self.sync("parent.jsonl", rows)
        guarded = list(rows)
        guarded[0] = codex(
            "session_meta",
            dict(
                id="child",
                thread_source="subagent",
                parent_thread_id="t",
                subagent_history_start_ordinal=10,
            ),
            0,
        )
        self.sync(
            "child.jsonl",
            guarded
            + [
                dict(
                    codex(
                        "event_msg",
                        row("thread_settings_applied", thread_id="child"),
                        10,
                    ),
                    ordinal=10,
                ),
                codex("turn_context", dict(turn_id="worker", model="gpt-6.2-sol"), 11),
                receipt("child", "worker", "wr", 12),
            ],
        )
        self.assertEqual(len(self.read("trail_exchanges")), 2)
        self.assertEqual(len(self.read("trail_usage")), 2)
        v = native("legacy")[:4]

        def total(n):
            return codex(
                "event_msg",
                row(
                    "token_count",
                    info=dict(
                        total_token_usage=dict(
                            input_tokens=n, cached_input_tokens=0, output_tokens=0
                        )
                    ),
                ),
                6,
            )

        self.sync("legacy.jsonl", v + [total(15), total(15), total(2), total(3)])
        self.assertEqual(
            sorted(
                r["input"]
                for r in self.read("trail_usage")
                if r["method"] == "total_delta"
            ),
            [1, 15],
        )

    def test_bounded_lines_replayed_at_tail(self):
        p = self.write("big.jsonl", [codex("session_meta", dict(id="big"), 0)])
        with p.open("ab") as f:
            f.write(b"X" * 350)
        with patch.object(index, "LINE_LIMIT", 150):
            index.sync_file(self.db, "codex", p)
            start = self.read("sources")[0]["cursor"]
            self.assertLess(start, p.stat().st_size)
            with p.open("ab") as f:
                f.write(b"\n")
            index.sync_file(self.db, "codex", p)
            self.assertEqual(self.read("sources")[0]["skipped"], 1)
            self.assertEqual(self.read("sources")[0]["cursor"], p.stat().st_size)

    def test_cumulative_and_exact_last_call_never_double_count(self):
        rows = native()
        info = rows[6]["payload"]["info"]
        info["last_token_usage"] = dict(info["total_token_usage"])
        p = self.sync("rollout.jsonl", rows[:7])
        self.assertEqual([r["method"] for r in self.read("trail_usage")], ["last_call"])
        self.write(p.name, rows[7:], "a")
        index.sync_file(self.db, "codex", p)
        self.assertEqual([r["method"] for r in self.read("trail_usage")], ["receipt"])

    def test_parser_version_replay_retains_only_previously_captured_text(self):
        path = self.sync("old.jsonl", native(), keep_text=True)
        added = [
            codex("event_msg", row("user_message", message="metadata only private"), 20)
        ]
        self.write(path.name, added, "a")
        index.sync_file(self.db, "codex", path)
        with patch.object(index, "PARSER_REVISION", index.PARSER_REVISION + 1):
            self.assertEqual(index.sync_file(self.db, "codex", path)[0], "indexed")
            self.assertEqual(index.sync_file(self.db, "codex", path)[0], "unchanged")
            content = self.db.execute(
                "SELECT prompt,final FROM exchanges ORDER BY started"
            ).fetchall()
            self.assertEqual(
                tuple(content[0]), ("Please test this feature", "Verified result.")
            )
            self.assertEqual(tuple(content[1]), (None, None))
            self.assertEqual(
                index.sync_file(self.db, "codex", path, keep_text=True)[0], "indexed"
            )
            self.assertEqual(
                self.db.execute(
                    "SELECT prompt FROM exchanges ORDER BY started DESC LIMIT 1"
                ).fetchone()[0],
                "metadata only private",
            )
        with self.assertRaisesRegex(ValueError, "newer"):
            index.sync_file(self.db, "codex", path)

    def test_verified_account_intervals(self):
        p = self.sync("one.jsonl", native())
        stamp = self.read("trail_usage")[0]["timestamp"]
        args = Namespace(
            account="opaque-a",
            provider="openai",
            session="t",
            start=stamp - 1,
            end=stamp,
        )
        with redirect_stdout(io.StringIO()):
            index.bind_window(args, self.db)
            self.assertIsNone(
                self.read("trail_usage")[0]["account"]
            )  # end is exclusive
            args.account, args.start, args.end = "opaque-b", stamp, stamp + 1
            index.bind_window(args, self.db)
            index.bind_window(args, self.db)
            self.assertEqual(self.read("trail_usage")[0]["account"], "opaque-b")
            args.account = "bad-conflict"
            with self.assertRaises(ValueError):
                index.bind_window(args, self.db)
        self.assertEqual(len(self.read("billing_windows")), 2)
        with self.assertRaises(ValueError):
            index.sync_file(self.db, "codex", p, account="bad-conflict")

    def test_on_demand_never_persists_private_text_and_verifies_source(self):
        p = self.sync("chosen.jsonl", native())
        ex = self.read("trail_exchanges")[0]
        args = Namespace(id=ex["id"], source=str(p), include_text=True)
        with redirect_stdout(io.StringIO()) as out:
            index.cmd_show(args, self.db)
        record = json.loads(out.getvalue())
        self.assertEqual(
            (record["prompt"], record["final"], record["text_source"]),
            ("Please test this feature", "Verified result.", "on-demand"),
        )
        self.assertIsNone(self.read("exchanges")[0]["prompt"])
        self.assertIsNone(self.read("exchanges")[0]["final"])
        with (
            patch.object(index, "default_roots", return_value=[("codex", self.root)]),
            redirect_stdout(io.StringIO()) as out,
        ):
            args.source = None
            index.cmd_show(args, self.db)
            self.assertEqual(json.loads(out.getvalue())["text_source"], "on-demand")
        other = self.write("other.jsonl", native())
        args.source = str(other)
        with self.assertRaisesRegex(ValueError, "selected source"):
            index.cmd_show(args, self.db)
        args.source = str(p)
        self.write(p.name, native("different"))
        with self.assertRaisesRegex(ValueError, "selected source"):
            index.cmd_show(args, self.db)
        rows = native()
        rows[4]["payload"]["name"] = "mcp__gmail__read_email"
        self.write(p.name, rows)
        with self.assertRaisesRegex(ValueError, "selected source"):
            index.cmd_show(args, self.db)

    def test_unrelated_files_rejected_without_permission_or_content_changes(self):
        for name in ("foreign.sqlite3", "empty", "file"):
            path = self.root / name
            if name == "foreign.sqlite3":
                foreign = sqlite3.connect(path)
                foreign.execute("CREATE TABLE unrelated(a)")
                foreign.close()
            else:
                path.write_bytes(b"" if name == "empty" else b"private file")
            path.chmod(0o644)
            prior = path.read_bytes()
            with self.assertRaises(ValueError):
                index.open_db(path)
            self.assertEqual(path.stat().st_mode & 0o777, 0o644)
            self.assertEqual(path.read_bytes(), prior)
            self.assertFalse(Path(str(path) + "-wal").exists())

    def test_steering_group_and_observed_settings(self):
        rows = native()
        rows[1]["payload"].update(effort="high", service_tier="priority", speed="fast")
        steer = codex(
            "event_msg", row("user_message", message="also check recovery"), 4
        )
        extra = receipt("t", "turn", "later", 5)
        extra["payload"]["speed"] = "standard"
        rows = rows[:8] + [steer, extra] + rows[8:]
        p = self.sync("steering.jsonl", rows)
        segments = self.read("trail_exchanges")
        self.assertEqual(len(segments), 2)
        ex = index.exchange_detail(self.db, segments[1]["id"])
        self.assertEqual([r["id"] for r in ex["prompts"]], [r["id"] for r in segments])
        self.assertEqual(
            [(r["effort"], r["service_tier"], r["speed"]) for r in ex["usage"]],
            [("high", "priority", "fast"), ("high", "priority", "standard")],
        )
        args = Namespace(id=segments[1]["id"], include_text=True, source=str(p))
        with redirect_stdout(io.StringIO()) as out:
            index.cmd_show(args, self.db)
        reread = json.loads(out.getvalue())
        self.assertEqual(
            [pr["text"] for pr in reread["prompts"]],
            ["Please test this feature", "also check recovery"],
        )
        self.assertEqual(reread["final"], "Verified result.")
        self.assertTrue(all(r["prompt"] is None for r in self.read("exchanges")))
        args = Namespace(
            scope=None,
            project=None,
            since=None,
            until=None,
            output=None,
            format="exchanges",
            include_text=False,
        )
        with redirect_stdout(io.StringIO()) as out:
            index.cmd_export(args, self.db)
        exported = [json.loads(s) for s in out.getvalue().splitlines()]
        self.assertEqual([len(rec["prompts"]) for rec in exported], [2])
        self.assertEqual(len(exported[0]["usage"]), 2)

    def test_native_meters_changed_and_confirmed_with_verified_lease_only(self):
        rows = native()
        start = 1790856000  # UTC epoch for 2026-10-01 12:00

        def meter(at, used, group="codex", minutes=300):
            return codex(
                "event_msg",
                row(
                    "token_count",
                    rate_limits={
                        "limit_id": group,
                        "limit_name": "private display",
                        "plan_type": "pro",
                        "primary": dict(
                            used_percent=used,
                            window_minutes=minutes,
                            resets_at=start + 1200,
                        ),
                        "credits": {"balance": "private balance"},
                    },
                ),
                at,
            )

        rows.extend(
            [
                meter(6, 5),
                meter(7, 5),
                meter(8, 5),
                meter(9, 9),
                meter(10, 12, "work", 10080),
            ]
        )
        self.sync("meter.jsonl", rows)
        self.assertEqual(len(self.read("native_meter_segments")), 3)
        points = self.read("trail_native_meters")
        self.assertEqual(sorted(r["at"] - start for r in points), [6, 8, 9, 10])
        self.assertTrue(all(r["account"] is None for r in points))
        self.assertEqual(
            {r["bucket"] for r in points}, {"primary", "group-work-weekly"}
        )
        self.assertNotIn("private", json.dumps([dict(r) for r in points]))
        with redirect_stdout(io.StringIO()):
            index.bind_window(
                Namespace(
                    provider="openai",
                    account="payer",
                    session="t",
                    start=start + 8,
                    end=start + 10,
                ),
                self.db,
            )
        self.assertEqual(
            [
                r[0] - start
                for r in self.db.execute(
                    "SELECT at FROM trail_native_meters WHERE account='payer' ORDER BY at"
                )
            ],
            [8, 9],
        )

    def test_agy_privacy(self):
        rows = [
            dict(
                type="USER_INPUT",
                source="USER_EXPLICIT",
                step_index=1,
                created_at=moment(1),
                content="<USER_REQUEST>write tests</USER_REQUEST>",
            ),
            dict(
                type="PLANNER_RESPONSE",
                source="MODEL",
                step_index=2,
                created_at=moment(2),
                input_tokens=20,
                output_tokens=2,
                cache_read_tokens=4,
                model="gemini-3",
                tool_calls=[dict(name="test")],
                thinking="do not persist",
            ),
        ]
        p = self.write("abcdef012.jsonl", rows)
        index.sync_file(self.db, "antigravity", p)
        self.assertEqual(self.read("trail_exchanges")[0]["session_key"], "abcdef")
        record = index.exchange_detail(
            self.db, self.read("trail_exchanges")[0]["id"], True
        )
        self.assertIsNone(record["prompt"])
        self.assertNotIn("do not persist", json.dumps(record))
