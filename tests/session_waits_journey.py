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
        # Decision records carry their own request time. A duplicate must contribute once.
        def decision(seq, request, state, start, end):
            return event(seq, "approval.requested" if state == "reviewing" else "approval.decided",
                         f"approval/{session}/{request}",
                         dict(wrapper_session=session, approval_id=f"{session}/{request}", state=state,
                              requested_at=start, decided_at=end))
        decisions = [decision(1,1,"approved",10,10), decision(2,1,"approved",10,10),
                     decision(3,2,"approved",10,13), decision(4,3,"approved",10,20),
                     decision(5,4,"escalated",10,12), decision(6,4,"answered",10,25),
                     decision(7,5,"reviewing",10,None), decision(8,6,"withdrawn",10,11),
                     decision(9,7,"approved",10,None), decision(10,8,"approved",10,14),
                     decision(11,8,"escalated",10,15), decision(12,9,"answered",10,17),
                     decision(13,10,"withdrawn",10,25), decision(14,10,"approved",10,20),
                     decision(15,11,"escalated",10,12), decision(16,11,"approved",10,19),
                     decision(17,12,"escalated",10,20), decision(18,12,"answered",10,11),
                     decision(19,13,"approved",10,12), decision(20,13,"answered",10,14)]
        summary = run(page_cmd,dict(page,events=decisions,gap=None,next=len(decisions),head=len(decisions)))["review_decisions"]
        assert summary["requests_observed"] == 13
        assert summary["approved"] == dict(observed=7,timed=5,p50_seconds=9,p95_seconds=10,max_seconds=10)
        assert summary["escalated"] == dict(observed=2,timed=1,p50_seconds=2,p95_seconds=2,max_seconds=2)
        assert (summary["review_only"],summary["withdrawn_without_decision"],summary["unclassified"]) == (1,1,2)
        empty_report = run(["session-waits","--session","absent"])["review_decisions"]
        assert empty_report["requests_observed"] == 0 and empty_report["approved"]["p95_seconds"] is None
        assert captured["review_decisions"] == report["review_decisions"]
        # Each launch choice has its own scope and lifetime, independent of model approvals.
        def launch(seq, ordinal, kind, phase, at):
            ident = "a" * 64 + f".{ordinal}.{kind}"
            data = dict(wrapper_session=session, choice_id=ident, kind=kind, phase=phase)
            out = event(seq,"approval.launch.observed","approval/"+ident,data)
            return dict(out,source="daemon",refs={"session":session},time=at,received=at)
        begin = "2024-02-29T23:59:59.975Z"
        written = "2024-03-01T00:00:00.010Z"
        advanced = "2024-03-01T00:00:00.026Z"
        records = [
            launch(1,1,"folder_trust","presented",begin),
            launch(2,1,"folder_trust","input_written",written),
            launch(3,1,"folder_trust","input_written",written),
            launch(4,1,"folder_trust","client_advanced",advanced),
            launch(5,2,"folder_trust","client_advanced",advanced),
            launch(6,3,"folder_trust","input_written",written),
            launch(7,3,"folder_trust","outcome_unknown",advanced),
            launch(8,4,"copy_conversation","waiting_for_person",begin),
            launch(9,4,"copy_conversation","withdrawn",written),
            launch(10,5,"confirm_copy","input_written",advanced),
            launch(11,5,"confirm_copy","client_advanced",written),
            dict(launch(12,6,"folder_trust","input_written",written), trust="declared"),
            dict(launch(13,7,"folder_trust","input_written",written), source="plugin"),
        ]
        def choices(events):
            end = events[-1]["seq"] if events else 0
            return dict(page, events=events, gap=None, next=end, head=end)
        read = run(page_cmd, choices(records))
        assert read["review_decisions"]["requests_observed"] == 0
        kinds = read["launch_choices"]
        assert kinds["choices_observed"] == 5
        folder = kinds["by_kind"]["folder_trust"]
        assert folder["choices_observed"] == 3 and folder["phases"]["input_written"] == 2
        assert folder["phases"]["client_advanced"] == 2 and folder["phases"]["outcome_unknown"] == 1
        assert folder["input_to_advance_ms"] == dict(timed=1,p50_ms=16,p95_ms=16,max_ms=16)
        assert kinds["by_kind"]["copy_conversation"]["phases"] == dict(waiting_for_person=1,withdrawn=1)
        assert kinds["by_kind"]["confirm_copy"]["input_to_advance_ms"]["timed"] == 0
        # Two endpoints with unreliable clocks retain both observed phases, without a latency.
        for bad_time in ("2024-02-30T23:59:59.975Z","2024-03-01T24:00:00.010Z",
                         "2024-03-01T00:00:00Z",None):
            sample=[records[1],dict(records[3],time=bad_time,received=bad_time)]
            out=run(page_cmd,choices(sample))["launch_choices"]["by_kind"]["folder_trust"]
            assert out["phases"] == dict(input_written=1,client_advanced=1)
            assert out["input_to_advance_ms"] == dict(timed=0,p50_ms=None,p95_ms=None,max_ms=None)
        for extra in [launch(14,1,"folder_trust","outcome_unknown",advanced),
                      launch(14,1,"folder_trust","input_written",advanced)]:
            out=run(page_cmd,choices([records[1],records[3],extra]))["launch_choices"]["by_kind"]["folder_trust"]
            assert out["choices_observed"]==1 and out["input_to_advance_ms"]["timed"]==0
        for phases in (["presented","input_written","waiting_for_person","client_advanced"],
                       ["input_written","client_advanced","waiting_for_person"]):
            receipts=[launch(i+1,8,"folder_trust",phase,advanced) for i,phase in enumerate(phases)]
            out=run(page_cmd,choices(receipts))["launch_choices"]["by_kind"]["folder_trust"]
            assert out["phases"] == dict.fromkeys(phases,1)
            assert out["input_to_advance_ms"]["timed"]==0
        assert report["launch_choices"] is None
        assert "a"*64 not in json.dumps(read) and session not in json.dumps(read)
        for changed in [dict(records[0], refs={"session":"different"}),
                        dict(records[0], subject="approval/unknown"),
                        dict(records[0], data=dict(records[0]["data"],kind="confirm_copy"))]:
            run(page_cmd,choices([changed]),success=False,path=empty)
        for tail in ("0.folder_trust","01.folder_trust","4097.folder_trust","1.other"):
            bad_id="a"*64+"."+tail
            changed=dict(records[0], subject="approval/"+bad_id, data=dict(records[0]["data"],choice_id=bad_id))
            run(page_cmd,choices([changed]),success=False,path=empty)
        # Duration comes from the wrapper's monotonic timer. The page's wall clock may change.
        def lifecycle(seq, suffix, phase, record="record-a", **data):
            subject, refs = ("session/" + record, {"session": record}) if record else ("wrapper-session/" + session, {})
            base = event(seq, "session." + phase, subject, dict(wrapper_session=session, **data))
            key = {"a":"wa-19f83-1", "b":"wa-19f83-3", "c":"wa-19f83-2"}.get(suffix,suffix)
            return dict(base, id=f"report/{session}/{key}", source="daemon", refs=refs)
        begin = lifecycle(1,"a","started")
        finish = lifecycle(2,"b","ended",duration_secs=12,exit_code=7)
        def lifetime(rows):
            return run(page_cmd,choices(rows),path=empty)["wrapper_lifetime"]
        assert report["wrapper_lifetime"] is None
        assert lifetime([])["state"] == "unobserved"
        assert lifetime([begin]) == dict(state="start_only",elapsed_seconds_floor=None,exit_code=None)
        assert lifetime([finish]) == dict(state="end_only",elapsed_seconds_floor=None,exit_code=None)
        assert lifetime([begin,finish]) == dict(state="complete",elapsed_seconds_floor=12,exit_code=7)
        assert lifetime([lifecycle(1,"a","started",record=None),finish])["state"] == "complete"
        assert lifetime([begin,dict(finish,seq=3,time="1969-12-31T23:59:59.000Z")])["elapsed_seconds_floor"] == 12
        assert lifetime([begin,dict(begin,seq=2),dict(finish,seq=3)])["state"] == "complete"
        malformed = dict(finish,data=dict(finish["data"],exit_code="wrong"))
        for item in [malformed,dict(finish,subject="session/unrelated"),dict(finish,id="report/other/b")]:
            run(page_cmd,choices([begin,item]),success=False,path=empty)
        for rows in [[finish,dict(begin,seq=3)], [begin,lifecycle(2,"c","started"),dict(finish,seq=3)],
                     [begin,finish,dict(finish,seq=3,data=dict(finish["data"],duration_secs=9))],
                     [begin,lifecycle(2,"a","ended",duration_secs=1,exit_code=0)],
                     [begin,lifecycle(2,"b","ended",record="other",duration_secs=1,exit_code=0)]]:
            assert lifetime(rows) == dict(state="ambiguous",elapsed_seconds_floor=None,exit_code=None)
        for key in ("wb-19f83-3", "wa-19f84-3", "wa-19f83-0", "anonymous", "wa-0-3"):
            assert lifetime([begin,lifecycle(2,key,"ended",duration_secs=5,exit_code=0)])["state"] == "ambiguous"
        assert lifetime([lifecycle(1,"wa-19f83-9","started"),finish])["state"] == "ambiguous"
        assert lifetime([dict(begin,source="declared"),dict(finish,trust="declared")])["state"] == "unobserved"
        assert lifetime([begin,lifecycle(2,"b","ended",duration_secs=0,exit_code=0)])["elapsed_seconds_floor"] == 0
        for name in ("a b", "a\nb", "a\u2003b", "a\x7fb", "é"*129, "x"*257):
            run(page_cmd,choices([lifecycle(1,"a","started",record=name),lifecycle(2,"b","ended",record=name,duration_secs=2,exit_code=0)]),success=False,path=empty)
        for name in ("group/nested", "é"*128):
            assert lifetime([lifecycle(1,"a","started",record=name),lifecycle(2,"b","ended",record=name,duration_secs=2,exit_code=0)])["state"] == "complete"
        assert not empty.exists()
        # The source is explicitly capped. A partial answer could double-count or miss a terminal state.
        for base in range(0,4100,1000):
            many = [rec(i,"escalated",10,20,"busy") for i in range(base,min(base+1000,4100))]
            run(["record-approvals"],many)
        run(["session-waits","--session","busy"],success=False)
        print("35 observed seconds, 5 unknown waits, 3 activity observations, scoped read-only database and host page passed.")


if __name__ == "__main__":
    main(str(Path(sys.argv[1]).resolve()))
