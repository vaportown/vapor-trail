# Copyright (c) 2026 XTE Industries LLC
# SPDX-License-Identifier: MIT
"""Check the installed Trail reader with a disposable ledger and captured event pages."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def main(binary):
    session = "wait-fixture"
    sentinel = "PRIVATE-FIXTURE-MUST-NOT-APPEAR"
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp)
        db = home / "trail.db"
        env = {"HOME": tmp, "PATH": os.defpath, "TMPDIR": tmp}

        def run(command, payload=None, success=True, path=db):
            stdin = payload if isinstance(payload, bytes) else json.dumps(payload).encode()
            proc = subprocess.run([binary, "--db", path, *command], input=stdin, capture_output=True, env=env)
            assert (proc.returncode == 0) == success, (proc.returncode, proc.stderr[:150])
            assert sentinel.encode() not in proc.stdout + proc.stderr
            return json.loads(proc.stdout) if success else None

        cmd = ["session-waits", "--session", session]
        page_cmd = [*cmd, "--events-page", "--host", "workstation", "--log", "log-A", "--after", "0"]
        run(cmd, success=False)
        assert not db.exists()

        def rec(num, state, requested, decided, wrapper=session):
            return dict(approval_id=f"{wrapper}/{num}", session_id=wrapper, state=state,
                        requested_at_secs=requested, decided_at_secs=decided,
                        provider="codex", account_id="demo-harness", kind="tool",
                        summary=sentinel, rationale=sentinel)

        rows = [rec(1, "reviewing", 2, None), rec(1, "escalated", 2, 10),
                rec(1, "answered", 2, 30), rec(2, "escalated", 8, 20),
                rec(2, "withdrawn", 8, 45), rec(3, "escalated", 40, 50),
                rec(4, "answered", 40, 60), rec(5, "approved", 1, 4),
                rec(6, "escalated", 1, 20), rec(6, "answered", 2, 30),
                rec(7, "escalated", 1, 20), rec(7, "approved", 1, 30),
                rec(8, "escalated", 1, 20), rec(8, "answered", 1, 50), rec(8, "withdrawn", 1, 30),
                rec(9, "answered", 1, 500, "other")]
        run(["record-approvals", "--include-text"], rows + rows[:1])
        before = db.read_bytes()
        report = run(cmd)
        assert report["person_wait_seconds_observed"] == 35
        assert (report["answered_after_escalation"], report["withdrawn_after_escalation"]) == (1,1)
        assert report["unknown_waits"] == 5 and report["without_recorded_escalation"] == 1
        assert report["activity_observations"] is None and db.read_bytes() == before
        assert run(["session-waits","--session","absent"])["person_wait_seconds_observed"] is None
        assert "wait-fixture" not in json.dumps(report)

        def event(seq, kind, subject, data, trust="internal"):
            return dict(seq=seq, id=f"event-{seq}", source="host/test", type=kind,
                        host="workstation", subject=subject, refs={}, trust=trust,
                        time="1970-01-01T00:00:01.000Z",received="1970-01-01T00:00:01.000Z",data=data)
        events = []
        for r in rows:
            data = dict(wrapper_session=r["session_id"], approval_id=r["approval_id"], state=r["state"],
                        requested_at=r["requested_at_secs"], decided_at=r["decided_at_secs"], private=sentinel)
            events.append(event(10+len(events), "approval.requested" if r["state"]=="reviewing" else "approval.decided",
                                "approval/"+r["approval_id"], data))
        events.append(event(40,"approval.decided","approval/"+rows[2]["approval_id"],events[2]["data"]))
        for seq, state, trust in [(41,"working","internal"),(42,"idle","internal"),(43,"needs_you","internal"),(44,"working","declared")]:
            events.append(event(seq,"session.activity.changed","wrapper-session/"+session,dict(wrapper_session=session, activity=state), trust))
        page = dict(host="workstation",log="log-A",events=events,gap=dict(**{"from":1,"to":9}),next=46,head=51)
        empty = home/"never-created"
        captured = run(page_cmd, page, path=empty)
        assert not empty.exists() and captured["coverage"]["retention_gap"]
        assert captured["activity_observations"] == dict(working=1,idle=1,needs_you=1)
        for key in ["person_wait_seconds_observed","answered_after_escalation","withdrawn_after_escalation","unknown_waits","without_recorded_escalation"]:
            assert captured[key] == report[key], key
        for bad in [dict(page, host="other"),dict(page,log="other"),dict(page,head=1),dict(page,events=events[::-1]),
                    dict(page,gap={"from":2,"to":9}),dict(page,events=[dict(events[1],host="other")]),
                    dict(page,events=[dict(events[1],subject=sentinel)]),dict(page,events=[events[0]]*501)]:
            run(page_cmd,bad,success=False,path=empty)
        run(page_cmd,b"X"*1_048_577,success=False,path=empty)
        run(page_cmd,{"unknown":sentinel},success=False,path=empty)
        assert not empty.exists()
        # An open escalation ends only when an observed decision supplies its second timestamp.
        assert run(page_cmd,dict(page, events=[events[1]]))["person_wait_seconds_observed"] is None
        # The source is explicitly capped. A partial answer could double-count or miss a terminal state.
        for base in range(0,4100,1000):
            many = [rec(i,"escalated",10,20,"busy") for i in range(base,min(base+1000,4100))]
            run(["record-approvals"],many)
        run(["session-waits","--session","busy"],success=False)
        print("35 observed seconds, 5 unknown waits, 3 activity observations, scoped read-only database and host page passed.")


if __name__ == "__main__":
    main(str(Path(sys.argv[1]).resolve()))
