"""Bounded native transcript decoding. Only approved scalar fields enter the index."""

import hashlib
import json
import math
import re
from datetime import datetime

TOKEN_LIMIT = 2**53 - 1
INJECTED = re.compile(
    r"^(?:# AGENTS\.md instructions|<INSTRUCTIONS>|<user_instructions>|<developer_instructions>|<environment_(?:context|details)>|<turn_aborted>|<local-command-|<command-name>|<system-reminder>|<task-notification>|<subagent_notification>|\[Message\]|PR watch:|This session is being continued|The following is a summary|You are a (?:newly spawned child agent|subagent)|Message Type: (?:NEW_TASK|MESSAGE))",
    re.I,
)
MAIL = re.compile(
    r"(?:\bmcp__[^\s]*?(?:gmail|protonmail|outlook|imap|inbox|read_email)|\b(?:mail\.proton\.me|mail\.google\.com|outlook\.live\.com|protonmail|rfc822)\b|^\s*(?:from|subject|message-id|reply-to):\s+|-----\s*(?:original|forwarded) message)",
    re.I | re.M,
)
MAIL_PATH = re.compile(
    r"(?:^|[/\\._-])(?:inbox|protonmail|email|mail)(?:$|[/\\._-])", re.I
)
SAFE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9:._/+@-]{0,119}\Z")


def obj(x):
    return x if isinstance(x, dict) else {}


def key(*parts):
    return hashlib.sha256(":".join(str(p) for p in parts).encode()).hexdigest()[:24]


def session_key(harness, native):
    return harness + ":" + key(harness, native)


def name(x):
    return x if isinstance(x, str) and SAFE_NAME.fullmatch(x) else "unknown"


def observed_settings(*records):
    """Return only explicit provider/harness values, preserving missing settings."""
    result = {}
    for record in records:
        for field, names in [
            (
                "effort",
                ("perTurnEffort", "effort", "reasoning_effort", "reasoningEffort"),
            ),
            ("service_tier", ("service_tier", "serviceTier")),
            ("speed", ("speed",)),
        ]:
            for alias in names:
                observed = name(record.get(alias))
                if observed != "unknown":
                    result[field] = observed
                    break
    return result


def timestamp(value):
    if isinstance(value, str):
        try:
            # Python 3.9 accepts only three or six fractional digits. Native logs
            # may contain nine. Preserve microseconds (the index clock precision).
            value = re.sub(
                r"(?<=\d{2}:\d{2}:\d{2})\.(\d+)",
                lambda m: "." + m[1][:6].ljust(6, "0"),
                value,
            )
            date = datetime.fromisoformat(value.replace("Z", "+00:00"))
            if date.tzinfo is None:
                return None
            return date.timestamp()
        except (ValueError, OverflowError):
            return None
    if (
        type(value) in (float, int)
        and math.isfinite(value)
        and 0 <= value < 253402300800
    ):
        return float(value)
    return None


def text_content(value):
    if isinstance(value, str):
        return value
    if isinstance(value, dict):
        return text_content(value.get("text") or value.get("user_response"))
    return "\n".join(
        x["text"]
        for x in (value if isinstance(value, list) else [])
        if isinstance(x, dict)
        and x.get("type") in ("text", "input_text", "output_text")
        and isinstance(x.get("text"), str)
    )


def human(value):
    text = text_content(value).strip()
    if text.startswith("<send_user_message_question_reply>"):
        try:
            answers = json.loads(
                text.split(">", 1)[1].split("</send_user_message_question_reply>", 1)[0]
            )
            text = "\n".join(
                a["answer"]
                for a in answers
                if isinstance(a, dict) and isinstance(a.get("answer"), str)
            )
        except (ValueError, TypeError):
            return ""
    text = re.sub(
        r"<image [^>]*>.*?</image>|\[Image #[0-9]+\]", "", text, flags=re.S
    ).strip()
    return "" if not text or INJECTED.search(text) else text


def count(x):
    return type(x) is int and 0 <= x <= TOKEN_LIMIT


def buckets(u, *, inclusive=False):
    i, o = u.get("input_tokens"), u.get("output_tokens")
    cr = u.get("cached_input_tokens", u.get("cache_read_input_tokens", 0))
    cw = u.get("cache_write_input_tokens", u.get("cache_creation_input_tokens", 0))
    if not all(count(n) for n in (i, cr, cw, o)) or (inclusive and cr + cw > i):
        return None
    reason = u.get("reasoning_output_tokens")
    if not count(reason) or reason > o:
        reason = None
    cache = obj(u.get("cache_creation"))
    small, large = (
        cache.get("ephemeral_5m_input_tokens"),
        cache.get("ephemeral_1h_input_tokens"),
    )
    if not count(small) or not count(large) or small + large != cw:
        small = large = None
    return (i - cr - cw if inclusive else i, cr, cw, o, reason, small, large)


class Decoder:
    """All cursor state is scalar metadata. Transient input is never serialized."""

    def __init__(self, db, source_id, state, keep_text, retained_text):
        self.db, self.source, self.s = db, source_id, state
        self.capture_all = keep_text
        self.retained_text = retained_text
        self.keep_text = keep_text or bool(
            retained_text.get(state.get("exchange"), (False, False))[1]
        )

    def meta(self, harness, native, kind="parent", parent=None, public=None):
        if not isinstance(native, str) or not native:
            return
        self.s.update(
            sid=session_key(harness, native),
            session_key=public or session_key(harness, native),
            kind=kind,
            parent=session_key(harness, parent) if isinstance(parent, str) else None,
        )

    def exchange(self, stamp, identity, words=None, *, worker=False):
        if not self.s.get("sid") or stamp is None:
            return
        if not worker and self.s.get("kind") == "worker":
            return
        eid = "e_" + key(self.s["sid"], identity)
        retained_prompt, retained_final = self.retained_text.get(eid, (False, False))
        self.keep_text = self.capture_all or retained_final
        keep_prompt = self.capture_all or retained_prompt
        blocked = (
            self.s.get("mail_path")
            or bool(words and MAIL.search(words))
            or bool(
                self.s.get("turn") and self.s.get("turn") == self.s.get("mail_turn")
            )
        )
        if self.s.get("exchange") and self.s["exchange"] != eid:
            self.db.execute(
                "UPDATE exchanges SET status='superseded' WHERE src=? AND id=? AND status='open'",
                (self.source, self.s["exchange"]),
            )
        self.s["exchange"] = eid
        self.s["mail"] = bool(blocked)
        self.db.execute(
            """INSERT OR IGNORE INTO exchanges
            (src,id,native_turn,started,ended,status,prompt,words,chars,blocked,model,effort,service_tier,speed)
            VALUES(?,?,?,?,?,'open',?,?,?,?,?,?,?,?)""",
            (
                self.source,
                eid,
                self.s.get("turn"),
                stamp,
                stamp,
                words if keep_prompt and not blocked else None,
                len(words.split()) if words and not blocked else 0,
                len(words) if words and not blocked else 0,
                bool(blocked),
                self.s.get("model", "unknown"),
                *(
                    self.s.get("settings", {}).get(k)
                    for k in ("effort", "service_tier", "speed")
                ),
            ),
        )
        if blocked:
            self.block()

    def block(self):
        self.s["mail"] = True
        if self.s.get("turn"):
            self.s["mail_turn"] = self.s["turn"]
            self.db.execute(
                "UPDATE exchanges SET prompt=NULL,final=NULL,words=0,chars=0,blocked=1 WHERE src=? AND native_turn=?",
                (self.source, self.s["turn"]),
            )
        self.db.execute(
            "UPDATE exchanges SET prompt=NULL,final=NULL,words=0,chars=0,blocked=1 WHERE src=? AND id=?",
            (self.source, self.s.get("exchange")),
        )

    def activity(self, stamp, status=None, final=None):
        if not self.s.get("exchange") or stamp is None:
            return
        if self.keep_text and final and MAIL.search(final):
            self.block()
        self.db.execute(
            """UPDATE exchanges SET ended=max(ended,?),status=coalesce(?,status),
            final=CASE WHEN blocked=0 THEN coalesce(?,final) END WHERE src=? AND id=?""",
            (
                stamp,
                status,
                final if self.keep_text and not self.s.get("mail") else None,
                self.source,
                self.s["exchange"],
            ),
        )

    def usage(
        self,
        stamp,
        identifier,
        model,
        numbers,
        method,
        root=None,
        exchange=None,
        settings=None,
    ):
        if not numbers or stamp is None or not self.s.get("sid"):
            return
        eid = exchange or self.s.get("exchange")
        if not eid:
            # Metadata for a call can survive even where its human prompt is missing.
            self.exchange(
                stamp, "unattributed:" + str(self.s.get("turn") or "start"), worker=True
            )
            eid = self.s.get("exchange")
            self.db.execute(
                "UPDATE exchanges SET status='unattributed' WHERE src=? AND id=?",
                (self.source, eid),
            )
        applied = self.s.get("settings", {}) if settings is None else settings
        values = [applied.get(k) for k in ("effort", "service_tier", "speed")]
        updated_metadata = [eid, name(model)] + values
        if self.s.get("exchange_metadata") != updated_metadata:
            self.db.execute(
                """UPDATE exchanges SET model=CASE WHEN model='unknown' THEN ? ELSE model END,
                effort=coalesce(effort,?),service_tier=coalesce(service_tier,?),speed=coalesce(speed,?)
                WHERE src=? AND id=?""",
                (name(model), *values, self.source, eid),
            )
            self.s["exchange_metadata"] = updated_metadata
        call = key(self.s["harness"], identifier)
        self.db.execute(
            """INSERT INTO calls
            (src,exchange_id,call_id,model,timestamp,input,cache_read,cache_write,output,reasoning,
             cache_write_5m,cache_write_1h,root_turn,method,effort,service_tier,speed)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(src,call_id) DO UPDATE SET
            input=excluded.input,cache_read=excluded.cache_read,cache_write=excluded.cache_write,
            output=excluded.output,reasoning=excluded.reasoning,cache_write_5m=excluded.cache_write_5m,
            cache_write_1h=excluded.cache_write_1h,
            effort=coalesce(excluded.effort,calls.effort),service_tier=coalesce(excluded.service_tier,calls.service_tier),
            speed=coalesce(excluded.speed,calls.speed)
            WHERE excluded.input>=calls.input AND excluded.output>=calls.output
            AND excluded.cache_read>=calls.cache_read AND excluded.cache_write>=calls.cache_write""",
            (
                self.source,
                eid,
                call,
                name(model),
                stamp,
                *numbers,
                root,
                method,
                *values,
            ),
        )

    def tool(self, stamp, ident, tool_name=None, status=None):
        if (
            not ident
            or not isinstance(ident, str)
            or stamp is None
            or not self.s.get("exchange")
        ):
            return
        tid = key(self.s["sid"], ident)
        if tool_name:
            if MAIL.search(str(tool_name)) or MAIL_PATH.search(str(tool_name)):
                self.block()
            self.db.execute(
                """INSERT OR IGNORE INTO tools(src,exchange_id,tool_id,name,started,status)
                               VALUES(?,?,?,?,?,'open')""",
                (self.source, self.s["exchange"], tid, name(tool_name), stamp),
            )
        elif status:
            self.db.execute(
                "UPDATE tools SET ended=?,status=? WHERE src=? AND tool_id=? AND started<=?",
                (stamp, status, self.source, tid, stamp),
            )
        self.activity(stamp)

    def codex_meters(self, raw, stamp):
        raw = obj(raw)
        if not raw or self.s.get("mail_path") or self.s.get("mail"):
            return
        group = raw.get("limit_id") or "codex"
        if not isinstance(group, str) or not re.fullmatch(
            r"[A-Za-z0-9._-]{1,80}", group
        ):
            return
        plan = name(raw.get("plan_type"))
        plan = None if plan == "unknown" else plan
        history = self.s.setdefault("meter_segments", {})
        for slot in ("primary", "secondary"):
            reading = obj(raw.get(slot))
            used, reset, minutes = (
                reading.get("used_percent"),
                reading.get("resets_at"),
                reading.get("window_minutes"),
            )
            if (
                type(used) not in (int, float)
                or not math.isfinite(used)
                or not 0 <= used <= 100
                or not count(reset)
                or reset <= stamp
            ):
                continue
            minutes = minutes if count(minutes) and minutes > 0 else None
            # A single weekly window sometimes occupies the primary slot.
            bucket = (
                "weekly"
                if slot == "secondary"
                or (minutes == 10080 and not raw.get("secondary"))
                else "primary"
            )
            if group != "codex":
                bucket = "group-" + group + "-" + bucket
            signature = [used, reset, minutes, plan]
            prior = history.get(bucket)
            if prior and stamp <= prior[1]:
                continue
            if prior and prior[2] == signature:
                self.db.execute(
                    "UPDATE native_meter_segments SET last_at=? WHERE src=? AND bucket=? AND first_at=?",
                    (stamp, self.source, bucket, prior[0]),
                )
                prior[1] = stamp
            else:
                self.db.execute(
                    "INSERT INTO native_meter_segments VALUES(?,?,?,?,?,?,?,?)",
                    (self.source, bucket, stamp, stamp, reset, used, plan, minutes),
                )
                history[bucket] = [stamp, stamp, signature]

    def codex(self, row, offset):
        p = obj(row.get("payload"))
        event, t, typ = p.get("type"), timestamp(row.get("timestamp")), row.get("type")
        if typ == "session_meta":
            if self.s.get("own"):
                return
            source = obj(p.get("source"))
            worker = (
                p.get("thread_source") == "subagent"
                or "subagent" in source
                or bool(p.get("agent_path"))
            )
            parent = (p.get("parent_thread_id") or obj(obj(source.get("subagent")).get("thread_spawn")).get("parent_thread_id")
                      or p.get("forked_from_id"))
            kind = "worker" if worker else "fork" if parent else "parent"
            self.meta("codex", p.get("id") or p.get("session_id"), kind, parent)
            self.s.update(
                own=key(p.get("id") or p.get("session_id")),
                guarded=bool(parent or worker),
                history_start=p.get("subagent_history_start_ordinal"),
                cwd=key(p["cwd"]) if p.get("cwd") else None,
                mail_path=bool(
                    self.s.get("mail_path") or MAIL_PATH.search(str(p.get("cwd", "")))
                ),
            )
            return
        if not self.s.get("own") or t is None:
            return
        if self.s.get("guarded"):
            if (
                event == "thread_settings_applied"
                and key(p.get("thread_id")) == self.s["own"]
                and (
                    self.s.get("history_start") is None
                    or row.get("ordinal") == self.s["history_start"]
                )
            ):
                self.s["guarded"] = False
            else:
                # Fork copies can repeat complete parent history with fresh timestamps.
                # A native per-response receipt proves ownership even without a boundary.
                if (
                    typ != "token_usage_record"
                    or key(p.get("thread_id")) != self.s["own"]
                ):
                    return
        if event in ("task_started", "turn_started") or typ == "turn_context":
            new_turn = key(p["turn_id"]) if p.get("turn_id") else None
            if new_turn and self.s.get("turn") != new_turn:
                self.s.update(
                    turn=new_turn, exchange=None, last_prompt=None, settings={}
                )
                self.s.pop("model", None)
            self.s.setdefault("settings", {}).update(observed_settings(p))
            if p.get("model"):
                self.s["model"] = name(p["model"])
            if self.s["kind"] == "worker" and not self.s.get("exchange"):
                self.exchange(t, self.s.get("turn") or offset, worker=True)
            return
        if typ == "token_usage_record":
            if not p.get("response_id") or key(p.get("thread_id")) != self.s["own"]:
                return
            turn = key(p["turn_id"]) if p.get("turn_id") else None
            eid = self.s.get("exchange")
            if turn and eid and not self.s.get("turn") and self.s["kind"] == "parent":
                self.s["turn"] = turn
                self.db.execute(
                    "UPDATE exchanges SET native_turn=? WHERE src=? AND id=? AND native_turn IS NULL",
                    (turn, self.source, eid),
                )
            if turn and self.s.get("turn") != turn:
                hit = self.db.execute(
                    "SELECT id FROM exchanges WHERE src=? AND native_turn=? AND started<=? ORDER BY started DESC LIMIT 1",
                    (self.source, turn, t),
                ).fetchone()
                eid = hit[0] if hit else "e_" + key(self.s["sid"], "receipt", turn)
                if not hit:
                    self.db.execute(
                        """INSERT OR IGNORE INTO exchanges(src,id,native_turn,started,ended,status,model)
                                    VALUES(?,?,?,?,?,'unattributed',?)""",
                        (self.source, eid, turn, t, t, name(p.get("model"))),
                    )
            self.usage(
                t,
                p["response_id"],
                p.get("model"),
                buckets(obj(p.get("usage")), inclusive=True),
                "receipt",
                key(p["root_turn_id"]) if p.get("root_turn_id") else None,
                eid,
                settings={
                    **(
                        self.s.get("settings", {}) if turn == self.s.get("turn") else {}
                    ),
                    **observed_settings(p, obj(p.get("usage"))),
                },
            )
            return
        if typ == "event_msg" and event == "token_count":
            self.codex_meters(p.get("rate_limits"), t)
            info = obj(p.get("info"))
            if not info:
                return
            total = buckets(obj(info.get("total_token_usage")), inclusive=True)
            if total is None:
                self.s["total"] = None
                return
            prev = self.s.get("total", [0] * 4 if self.s["kind"] == "parent" else None)
            self.s["total"] = total[:4]
            if prev is None:
                return
            delta = tuple(x - y for x, y in zip(total[:4], prev))
            if any(delta) and min(delta) >= 0:
                reported_last = buckets(
                    obj(info.get("last_token_usage")), inclusive=True
                )
                single = reported_last is not None and reported_last[:4] == delta
                self.usage(
                    t,
                    key(self.s["sid"], offset),
                    "unknown" if not self.s.get("model") else self.s["model"],
                    reported_last if single else delta + (None, None, None),
                    "last_call" if single else "total_delta",
                    self.s.get("turn"),
                )
            return
        if (typ == "event_msg" and event == "user_message") or (
            typ == "response_item" and event == "message" and p.get("role") == "user"
        ):
            msg = human(p.get("message") if typ == "event_msg" else p.get("content"))
            if not msg or self.s["kind"] == "worker":
                return
            previous = self.s.get("last_prompt")
            digest = key(msg)
            if (
                previous
                and previous[0] == digest
                and previous[1] != typ
                and abs(t - previous[2]) <= 2
                and not previous[3]
            ):
                previous[3] = True
                return
            self.s["last_prompt"] = [digest, typ, t, False]
            self.exchange(t, p.get("id") or offset, msg)
            return
        if (
            typ == "response_item"
            and event == "message"
            and p.get("role") == "assistant"
        ):
            final = (
                text_content(p.get("content"))
                if p.get("phase") == "final_answer" and self.keep_text
                else None
            )
            self.activity(
                t, "completed" if p.get("phase") == "final_answer" else None, final
            )
        elif typ == "event_msg" and event in (
            "task_complete",
            "turn_complete",
            "turn_aborted",
            "task_aborted",
        ):
            status = (
                "interrupted"
                if "aborted" in event
                else "failed"
                if p.get("error")
                else "completed"
            )
            self.activity(
                t,
                status,
                text_content(p.get("last_agent_message")) or None
                if self.keep_text
                else None,
            )
        elif typ == "response_item" and event in (
            "function_call",
            "custom_tool_call",
            "web_search_call",
        ):
            self.tool(
                t,
                p.get("call_id") or p.get("id") or str(offset),
                p.get("name") or event,
            )
        elif typ == "response_item" and event in (
            "function_call_output",
            "custom_tool_call_output",
        ):
            self.tool(t, p.get("call_id"), status="returned")

    def claude(self, row, offset):
        typ, t = row.get("type"), timestamp(row.get("timestamp"))
        sid = row.get("sessionId")
        if not isinstance(sid, str) or t is None or typ not in ("user", "assistant"):
            return
        worker = row.get("isSidechain") is True or bool(row.get("agentId"))
        if worker and not self.s.get("worker_file"):
            return  # Embedded/inherited worker records are accounted in their own stream.
        if self.s.get("worker_file") and not worker:
            return
        if not self.s.get("own"):
            native = row.get("agentId") if worker else sid
            if worker and native:
                native = sid + "/" + native
            self.meta(
                "claude",
                native,
                "worker" if worker else "parent",
                sid if worker else None,
            )
            self.s.update(
                own=key(sid),
                cwd=key(row["cwd"]) if row.get("cwd") else None,
                mail_path=bool(
                    self.s.get("mail_path") or MAIL_PATH.search(str(row.get("cwd", "")))
                ),
            )
        if self.s.get("own") != key(sid):
            return
        if worker and not self.s.get("exchange"):
            self.exchange(t, "worker", worker=True)
        msg = obj(row.get("message"))
        parts = msg.get("content")
        blocks = parts if isinstance(parts, list) else []
        if typ == "user":
            results = [
                p
                for p in blocks
                if isinstance(p, dict) and p.get("type") == "tool_result"
            ]
            for part in results:
                self.tool(
                    t,
                    part.get("tool_use_id"),
                    status="failed" if part.get("is_error") else "returned",
                )
            if (
                results
                or row.get("isMeta")
                or row.get("isCompactSummary")
                or row.get("isSynthetic")
                or row.get("turnOrigin") not in (None, "human", "user")
                or obj(row.get("origin")).get("kind")
                in (
                    "system",
                    "agent",
                    "tool",
                    "hook",
                    "automation",
                    "task-notification",
                    "task_notification",
                )
                or worker
            ):
                return
            prompt = human(parts)
            if prompt:
                self.s["settings"] = observed_settings(row)
                self.s.pop("model", None)
                self.exchange(t, row.get("uuid") or offset, prompt)
            return
        model = msg.get("model")
        if model:
            self.s["model"] = name(model)
        if not self.s.get("exchange"):
            self.exchange(t, "unattributed", worker=True)
        for part in blocks:
            if isinstance(part, dict) and part.get("type") == "tool_use":
                self.tool(t, part.get("id"), part.get("name") or "unknown")
        ident = msg.get("id") or row.get("requestId") or row.get("uuid")
        if ident and model != "<synthetic>":
            self.usage(
                t,
                ident,
                model,
                buckets(obj(msg.get("usage"))),
                "message",
                settings={
                    **self.s.get("settings", {}),
                    **observed_settings(row, msg, obj(msg.get("usage"))),
                },
            )
        final = msg.get("stop_reason") in ("end_turn", "stop_sequence")
        self.activity(
            t,
            "completed" if final else None,
            text_content(parts) if final and self.keep_text else None,
        )

    def antigravity(self, row, offset):
        typ, t = row.get("type"), timestamp(row.get("created_at"))
        if t is None:
            return
        if str(row.get("source", "")).lower() == "subagent":
            self.s["kind"] = "worker"
        if typ == "USER_INPUT":
            content = text_content(row.get("content"))
            if "<USER_REQUEST>" not in content or "</USER_REQUEST>" not in content:
                return
            msg = human(
                content.split("<USER_REQUEST>", 1)[1].split("</USER_REQUEST>", 1)[0]
            )
            if msg:
                self.exchange(t, key(row.get("step_index"), row.get("created_at")), msg)
            return
        if row.get("source") != "MODEL" or typ != "PLANNER_RESPONSE":
            if self.s.get("exchange") and row.get("source") == "MODEL":
                self.activity(t)
            return
        if not self.s.get("exchange"):
            self.exchange(t, "unattributed", worker=True)
        model = name(row.get("model"))
        numbers = buckets(
            {
                "input_tokens": row.get("input_tokens"),
                "output_tokens": row.get("output_tokens"),
                "cache_read_input_tokens": row.get("cache_read_tokens"),
            }
        )
        rid = key(self.s["sid"], json.dumps(row, sort_keys=True, separators=(",", ":")))
        self.usage(t, rid, model, numbers, "step", settings=observed_settings(row))
        for i, call in enumerate(row.get("tool_calls") or []):
            self.tool(
                t,
                obj(call).get("id") or rid + "-" + str(i),
                obj(call).get("name") or "unknown",
            )
        final = row.get("is_final") is True or row.get("phase") == "final_answer"
        # AGY's older format only marks a planner step DONE. A settled prose
        # response without a tool call is a candidate until the next step.
        candidate = (
            not row.get("tool_calls")
            and row.get("status") == "DONE"
            and bool(row.get("content"))
        )
        if row.get("tool_calls") and self.s.get("exchange"):
            self.db.execute(
                "UPDATE exchanges SET final=NULL,status='open' WHERE src=? AND id=? AND status='inferred'",
                (self.source, self.s["exchange"]),
            )
        self.activity(
            t,
            "completed" if final else "inferred" if candidate else None,
            text_content(row.get("content"))
            if (final or candidate) and self.keep_text
            else None,
        )
