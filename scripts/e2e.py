#!/usr/bin/env python3
"""End-to-end checks of the real focal binary, in a sandbox.

    scripts/e2e.py [path/to/focal] [--keep] [--only NAME]

Nothing real is touched: a throwaway Claude home, stand-in "session" processes that this script
starts itself (plain `sleep`), and fake `claude`, `rex` and `tmux` commands that only log what they
were asked to do. The screen itself is used through a pseudo-terminal (see `_drive`). No tokens are spent. Exit code 0 = PASS (budget warnings allowed), 1 = FAIL.

Add a check by writing a function named check_<something>(sb); it fails by raising AssertionError.
"""
import fcntl
import hashlib
import json
import os
import platform
import pty
import re
import select
import shutil
import signal
import stat
import struct
import subprocess
import sys
import tempfile
import termios
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MAC = platform.system() == "Darwin"
RAM_BUDGET_KB = 8 * 1024
START_BUDGET_MS = 50
FAKE_CARD = "What: sandbox card\nState: written by the fake model\nNext: nothing"
# The sandbox runs focal "inside Rex" (REX_BLOCK is set). These turn that into tmux (focal's own
# pane is %1) or into a plain terminal.
IN_TMUX = {"TMUX": "/tmp/tmux-sandbox/default,1,0", "TMUX_PANE": "%1", "REX_BLOCK": ""}
PLAIN = {"REX_BLOCK": ""}


def default_binary():
    name = "focal-macos" if MAC else "focal-linux"
    return os.path.join(ROOT, "target", "dist", name)


class Sandbox:
    def __init__(self, binary):
        self.binary = os.path.abspath(binary)
        self.dir = tempfile.mkdtemp(prefix="focal-e2e-")
        self.home = os.path.join(self.dir, "claude")
        self.work = os.path.join(self.dir, "work")
        self.bin = os.path.join(self.dir, "bin")
        self.fake_home = os.path.join(self.dir, "home")
        self.tmp = os.path.join(self.dir, "tmp")
        for d in (os.path.join(self.home, "sessions"), os.path.join(self.home, "projects", "-sandbox"), self.work, self.bin, self.fake_home, self.tmp):
            os.makedirs(d)
        self.store = os.path.join(self.dir, "store.json")
        self.claude_log = os.path.join(self.dir, "claude.log")
        self.rex_log = os.path.join(self.dir, "rex.log")
        self.tmux_log = os.path.join(self.dir, "tmux.log")
        self.host_pid_file = os.path.join(self.dir, "host_pid")
        self.procs = []
        self.warnings = []
        with open(os.path.join(self.dir, "card.txt"), "w") as fh:
            fh.write(FAKE_CARD + "\n")
        self._script("claude", f"""echo "$@" >> '{self.claude_log}'
case "$1" in -p) cat > '{self.dir}/claude.stdin'; cat '{self.dir}/card.txt';; --version) echo '9.9.9 (fake Claude Code)';; esac
exit 0""")
        self.fake_rex()
        self.fake_tmux()
        self.pane_program()  # this script is the "pane" that launched every stand-in

    def fake_tmux(self):
        # focal's own pane (%1) and another (%5) both descend from the "pane" process, so only
        # the own-pane rule keeps focal from picking %1, which is listed first.
        self._script("tmux", f"""printf '%s\\n' "$*" >> '{self.tmux_log}'
case "$1" in list-panes) pid=$(cat '{self.host_pid_file}'); echo "%1 $pid"; echo "%5 $pid";; esac
exit 0""")

    def fake_rex(self):
        blocks = '{"blocks":[{"block_id":"block:self","flavor":"com.superlogical.terminal.shell"},{"block_id":"block:host","flavor":"com.superlogical.terminal.shell"}]}'
        self._script("rex", f"""echo "$@" >> '{self.rex_log}'
case "$1 $2" in
  "block list") echo '{blocks}';;
  "block call") case "$*" in *block:host*) echo "{{\\"child\\":{{\\"pid\\":$(cat '{self.host_pid_file}' 2>/dev/null || echo 1)}}}}";; *) echo '{{"child":{{"pid":1}}}}';; esac;;
esac
exit 0""")

    def pane_program(self, pid=None):
        """What the fake terminals say their other pane (%5 / block:host) was started with. A
        session's own pid: the pane is just that session, as when focal resumed it into a new
        window. Nothing: a shell (this script), from which every stand-in was started by hand."""
        with open(self.host_pid_file, "w") as fh:
            fh.write(str(pid or os.getpid()))

    def _script(self, name, body):
        path = os.path.join(self.bin, name)
        with open(path, "w") as fh:
            fh.write("#!/bin/sh\n" + body + "\n")
        os.chmod(path, 0o755)

    def env(self, **extra):
        """A sealed environment: nothing is inherited that could lead focal to the developer's real
        home, real tools (claude, rex, tmux) or real terminal multiplexer."""
        env = {
            "HOME": self.fake_home,
            "PATH": f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin",
            "TMPDIR": self.tmp,
            "LANG": "en_US.UTF-8",
            "TERM": "xterm-256color",
            "VISUAL": "true",
            "CLAUDE_CONFIG_DIR": self.home,
            "FOCAL_STORE": self.store,
            "FOCAL_INDEX": os.path.join(self.dir, "index.json"),
            "FOCAL_CONFIG": os.path.join(self.dir, "config.toml"),
            "FOCAL_CLAUDE": os.path.join(self.bin, "claude"),
            "FOCAL_REX": os.path.join(self.bin, "rex"),
            "FOCAL_TMUX": os.path.join(self.bin, "tmux"),
            "REX_BLOCK": "block:self",
        }
        env.update(extra)
        return env

    def focal(self, *args, **env):
        return subprocess.run([self.binary, *args], env=self.env(**env), capture_output=True, text=True, timeout=120)

    def ok(self, *args, **env):
        r = self.focal(*args, **env)
        assert r.returncode == 0, f"`focal {' '.join(args)}` failed ({r.returncode}): {r.stderr.strip() or r.stdout.strip()}"
        return r.stdout

    def refused(self, *args, **env):
        r = self.focal(*args, **env)
        assert r.returncode == 1, f"`focal {' '.join(args)}` should have been refused, got exit {r.returncode}: {r.stdout.strip()}"
        return r.stderr

    def sessions(self, **env):
        return {s["id"]: s for s in json.loads(self.ok("ls", "--json", **env))["sessions"]}

    def table(self):
        if not os.path.exists(self.store):
            return {}
        with open(self.store) as fh:
            return json.load(fh)["sessions"]

    def model_calls(self):
        """Lines the fake `claude -p` was called with, so a check can look only at its own calls."""
        return [l for l in self.log(self.claude_log).splitlines() if l.startswith("-p ")]

    def config(self, text):
        path = os.path.join(self.dir, "config.toml")
        if text is None:
            if os.path.exists(path):
                os.remove(path)
        else:
            with open(path, "w") as fh:
                fh.write(text)

    def log(self, path):
        return open(path).read() if os.path.exists(path) else ""

    def starts(self, sid):
        """Every request, to any fake, to start Claude on this session."""
        logs = "".join(self.log(p) for p in (self.claude_log, self.rex_log, self.tmux_log))
        return [l for l in logs.splitlines() if l.endswith(f"--resume {sid}")]

    # ---- fixtures ------------------------------------------------------------------------------

    def transcript(self, sid, title, ask, pr=False, age_hours=5, cwd=None):
        ts = time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() - age_hours * 3600))
        recs = [
            {"type": "user", "origin": {"kind": "human"}, "message": {"content": ask}, "sessionId": sid, "cwd": cwd or self.work, "timestamp": ts, "gitBranch": "feat/sandbox"},
            {"type": "ai-title", "aiTitle": title, "sessionId": sid},
            {"type": "assistant", "timestamp": ts, "message": {"content": [{"type": "text", "text": f"Finished: {ask}."}, {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "gh pr create --fill"}}]}},
        ]
        if pr:
            recs.append({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "https://github.com/acme/app/pull/7"}]},
                         "toolUseResult": {"stdout": "https://github.com/acme/app/pull/7", "gitOperation": {"pr": {"number": 7, "url": "https://github.com/acme/app/pull/7", "action": "created"}}}})
        with open(os.path.join(self.home, "projects", "-sandbox", f"{sid}.jsonl"), "w") as fh:
            fh.write("\n".join(json.dumps(r) for r in recs) + "\n")

    def spawn_tree(self):
        """A stand-in session: a shell with two `sleep` children."""
        p = subprocess.Popen(["sh", "-c", "sleep 600 & sleep 600 & wait"], start_new_session=True)
        self.procs.append(p)
        time.sleep(0.3)
        kids = [int(x) for x in subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True).stdout.split()]
        assert len(kids) == 2, f"stand-in children not found: {kids}"
        return p, kids

    def proc_start(self, pid, shift=0):
        """Start time the way Claude Code records it: `Thu Jan  2 03:04:05 2025`, in UTC."""
        out = subprocess.run(["ps", "-o", "lstart=", "-p", str(pid)], capture_output=True, text=True, env={**os.environ, "TZ": "UTC", "LC_ALL": "C"}).stdout.strip()
        if shift:
            t = time.mktime(time.strptime(out, "%a %b %d %H:%M:%S %Y")) + shift
            out = time.strftime("%a %b %d %H:%M:%S %Y", time.localtime(t))
        return out

    def live_session(self, sid, title, status="idle", idle_hours=5, start_shift=0, with_transcript=True):
        p, kids = self.spawn_tree()
        now_ms = int(time.time() * 1000)
        meta = {"pid": p.pid, "sessionId": sid, "cwd": self.work, "procStart": self.proc_start(p.pid, start_shift), "status": status,
                "kind": "interactive", "name": f"auto-{sid}", "startedAt": now_ms - 6 * 3600 * 1000,
                "updatedAt": now_ms - idle_hours * 3600 * 1000, "statusUpdatedAt": now_ms - idle_hours * 3600 * 1000}
        with open(os.path.join(self.home, "sessions", f"{p.pid}.json"), "w") as fh:
            json.dump(meta, fh)
        if with_transcript:
            self.transcript(sid, title, f"work on {title}", age_hours=idle_hours)
        return p, kids

    def cleanup(self, keep):
        for p in self.procs:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
            try:
                p.wait(timeout=3)
            except subprocess.TimeoutExpired:
                pass
        if keep:
            print(f"sandbox kept at {self.dir}")
        else:
            shutil.rmtree(self.dir, ignore_errors=True)


def alive(pid):
    """Running and not a zombie."""
    out = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return bool(out) and not out.startswith("Z")


def gone(pids, timeout=12):
    end = time.time() + timeout
    while time.time() < end:
        if not any(alive(p) for p in pids):
            return True
        time.sleep(0.2)
    return False


# ---- checks ------------------------------------------------------------------------------------

def check_listing_past_sessions_and_search(sb):
    sb.transcript("past-0001", "Old billing export", "export the billing table", pr=True)
    s = sb.sessions()
    assert s["past-0001"]["state"] == "past" and s["past-0001"]["artifacts"] == 1 and s["past-0001"]["turns"] == 1, s["past-0001"]
    out = sb.ok("search", "pull/7")
    assert "Old billing export" in out and "PR #7 created" in out, out
    assert "0 match(es)" in sb.ok("search", "no-such-thing-xyz")
    assert "unknown option" in sb.refused("ls", "--jsno")


def check_listing_live_sessions(sb):
    p, kids = sb.live_session("idle-0001", "Idle helper")
    b, _ = sb.live_session("busy-0001", "Busy builder", status="busy")
    s = sb.sessions()
    row = s["idle-0001"]
    assert (row["state"], row["status"], row["pid"], row["children"]) == ("running", "idle", p.pid, 2), row
    assert row["footprint_bytes"] > 0 and row["suggest_park"] is True and row["name"] == "Idle helper", row
    assert (s["busy-0001"]["state"], s["busy-0001"]["pid"], s["busy-0001"]["suggest_park"]) == ("running", b.pid, False), "busy sessions are never suggested"
    listing = sb.ok("ls")
    assert "Idle helper" in listing and "Busy builder" in listing, listing
    # A done project never hides a running session: the screen lists what `focal ls` lists.
    data = json.load(open(sb.store)) if os.path.exists(sb.store) else {"projects": {}, "sessions": {}}
    before = json.dumps(data)
    data["projects"]["wrapped"] = {"name": "Wrapped up", "status": "done"}
    data["sessions"].setdefault("idle-0001", {})["project"] = "wrapped"
    try:
        with open(sb.store, "w") as fh:
            json.dump(data, fh)
        os.chmod(sb.store, 0o600)
        seen, _, code = _drive(sb, [("sessions indexed", CTRL_C)])
        assert code == 0 and "Wrapped up (done)" in seen[0] and "Idle helper" in seen[0] and "Busy builder" in seen[0], seen[0]
        assert "Idle helper" in sb.ok("ls")
    finally:
        with open(sb.store, "w") as fh:
            fh.write(before)


def check_park_stops_exactly_the_session_tree(sb):
    p, kids = sb.live_session("park-0001", "Parkable task")
    q, qkids = sb.live_session("bystander-1", "Bystander")
    calls_before = len(sb.model_calls())
    sb.config("[cards]\non_park = true\n")  # off by default: see check_a_fresh_install_spends_no_tokens_unasked
    try:
        out = sb.ok("park", "park-0001")
    finally:
        sb.config(None)
    assert gone([p.pid, *kids]), "the session and its children must be stopped"
    assert all(alive(x) for x in (q.pid, *qkids)), "another session must not be touched"
    entry = sb.table()["park-0001"]
    assert entry["parked"] and entry["title"] == "Parkable task" and entry["cwd"] == sb.work, entry
    assert entry["summary"].startswith("What: sandbox card"), "with cards.on_park = true a card is written on park"
    mine = sb.model_calls()[calls_before:]
    assert len(mine) == 1 and "--model haiku" in mine[0] and "--no-session-persistence" in mine[0] and "--strict-mcp-config" in mine[0], mine
    assert "Parkable task" in open(os.path.join(sb.dir, "claude.stdin")).read(), "the digest reached the model"
    assert sb.sessions()["park-0001"]["state"] == "parked", out


def check_refusals_leave_processes_alone(sb):
    p, kids = sb.live_session("busy-0002", "Busy compile", status="busy")
    w, wkids = sb.live_session("wait-0002", "Waiting on you", status="waiting")
    assert "is busy" in sb.refused("park", "busy-0002")
    assert "once it is idle" in sb.refused("close", "busy-0002")
    assert "is waiting" in sb.refused("park", "wait-0002")
    assert "once it is idle" in sb.refused("close", "wait-0002")
    assert "no session matches" in sb.refused("park", "does-not-exist")
    assert all(alive(x) for x in (p.pid, *kids, w.pid, *wkids))
    assert not {"busy-0002", "wait-0002"} & set(sb.table()), "a refused action records nothing"


def check_reused_pid_is_never_signalled(sb):
    # The session file names a live pid, but with a start time one hour off: a different process.
    p, kids = sb.live_session("reuse-0001", "Reused pid", start_shift=-3600)
    s = sb.sessions()["reuse-0001"]
    assert s["state"] != "running" and s["pid"] is None, f"must not be treated as running: {s}"
    assert "not running" in sb.refused("park", "reuse-0001")
    assert all(alive(x) for x in (p.pid, *kids)), "the unrelated process survived"
    # A session file whose process no longer exists at all.
    dead = subprocess.Popen(["true"])
    dead.wait()
    meta = {"pid": dead.pid, "sessionId": "dead-0001", "cwd": sb.work, "procStart": "Thu Jan  1 00:00:00 2026", "status": "idle", "kind": "interactive", "name": "gone"}
    with open(os.path.join(sb.home, "sessions", f"{dead.pid}.json"), "w") as fh:
        json.dump(meta, fh)
    assert sb.sessions().get("dead-0001", {}).get("state") != "running", "a dead pid is not a running session"


def check_close_stops_and_closes_the_pane(sb):
    # Started by hand from a shell in the pane: the session stops, the shell's pane stays.
    s, skids = sb.live_session("close-0000", "Finished from a shell")
    closes = sb.log(sb.rex_log).count("block close")
    out = sb.ok("close", "close-0000")
    assert gone([s.pid, *skids]), "the session and its children must be stopped"
    assert out.strip() == "closed: stopped 3 processes; its Rex shell pane stays open", out
    assert sb.log(sb.rex_log).count("block close") == closes, "a shell's pane (and its scrollback) is never closed"
    assert sb.table()["close-0000"]["closed"]
    # The pane's own program is the session: the pane is closed with it.
    p, kids = sb.live_session("close-0001", "Finished feature")
    sb.pane_program(p.pid)
    try:
        out = sb.ok("close", "close-0001")
    finally:
        sb.pane_program()
    assert gone([p.pid, *kids]), "the session and its children must be stopped"
    assert "closed its Rex pane" in out, out
    assert "block close block:host" in sb.log(sb.rex_log), "the hosting pane was asked to close"
    assert "block close block:self" not in sb.log(sb.rex_log), "focal's own pane is never closed"
    entry = sb.table()["close-0001"]
    assert entry["closed"] and not entry["parked"], entry
    assert sb.sessions()["close-0001"]["state"] == "closed"
    assert "already closed" in sb.refused("close", "close-0001")
    # A closed session stays in the list (greyed) for 7 days, then leaves it by itself; the header
    # counts the ones shown. Search still finds the older one, and it can be resumed from there.
    with open(sb.store) as fh:
        data = json.load(fh)
    for sid, days in (("close-0000", 6), ("close-0001", 8)):
        data["sessions"][sid]["closed_at"] = int(time.time()) - days * 86400
    with open(sb.store, "w") as fh:
        json.dump(data, fh)
    # The 7 days run from the last activity, so the older one's last message is 8 days old too.
    sb.transcript("close-0001", "Finished feature", "work on Finished feature", age_hours=8 * 24)
    old = time.time() - 8 * 86400  # and so is the file (the cache goes by size and whole seconds)
    os.utime(os.path.join(sb.home, "projects", "-sandbox", "close-0001.jsonl"), (old, old))
    seen, _, code = _drive(sb, [("sessions indexed", CTRL_C)])
    shown = [e for e in data["sessions"].values() if e["closed"] and time.time() - e["closed_at"] < 7 * 86400]
    assert code == 0 and "Finished from a shell" in seen[0] and "Finished feature" not in seen[0], seen[0]
    assert re.search(r"✓ ?(\d+)", seen[0].splitlines()[0]).group(1) == str(len(shown)), f"the header counts the closed sessions shown ({len(shown)}):\n{seen[0]}"
    out = sb.ok("search", "Finished", "feature")
    assert "closed" in out and "1 match(es)" in out, out
    assert "resumed 'Finished feature' in a new Rex window" in sb.ok("resume", "close-0001")
    assert not sb.table()["close-0001"]["closed"], "resuming it clears the closed mark"


def check_resume_issues_the_right_command(sb):
    sb.transcript("resume-0001", "Resumable work", "continue the migration")
    out = sb.ok("resume", "resume-0001")
    assert "resumed 'Resumable work' in a new Rex window" in out, out
    line = [l for l in sb.log(sb.rex_log).splitlines() if l.startswith("run ")][-1]
    assert f"--cwd {sb.work}" in line and line.endswith("--resume resume-0001"), line
    assert os.path.join(sb.bin, "claude") in line and "--interactive" not in line, line
    # Resuming into the background was removed: --bg is an unknown option in every terminal.
    sb.transcript("resume-bg-0", "Background", "carry on quietly")
    for env in (dict(), IN_TMUX, PLAIN):
        assert "unknown option '--bg' for `focal resume`" in sb.refused("resume", "resume-bg-0", "--bg", **env)
    assert sb.starts("resume-bg-0") == [] and "resume-bg-0" not in sb.table(), "refused before anything is started or recorded"


def check_two_resumes_in_a_row_start_only_one(sb):
    sb.transcript("twice-0001", "Resumed twice", "pick this up")
    assert "resumed 'Resumed twice'" in sb.ok("resume", "twice-0001")
    err = sb.refused("resume", "twice-0001")
    assert "was resumed" in err and "try again in" in err, err
    assert "was resumed" in sb.refused("open", "twice-0001", **IN_TMUX), "open on a stopped session is a resume"
    assert len(sb.starts("twice-0001")) == 1, sb.starts("twice-0001")
    # Four at the same moment (a double click, the screen and a script): exactly one wins.
    sb.transcript("twice-0002", "Resumed at once", "pick this up too")
    running = [subprocess.Popen([sb.binary, "resume", "twice-0002"], env=sb.env(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) for _ in range(4)]
    try:
        codes = sorted(p.wait(timeout=60) for p in running)
    finally:
        for p in running:
            if p.poll() is None:
                p.kill()
                p.wait()
    assert codes == [0, 1, 1, 1], codes
    assert len(sb.starts("twice-0002")) == 1, sb.starts("twice-0002")
    # A resume that failed is not held back: the folder is missing, then it is there.
    folder = os.path.join(sb.dir, "comes-back")
    sb.transcript("twice-0003", "Retried", "try me again", cwd=folder)
    assert "no longer exists" in sb.refused("resume", "twice-0003")
    os.makedirs(folder)
    sb._script("rex", "echo 'rex is not answering' >&2; exit 1")
    try:
        assert "rex is not answering" in sb.refused("resume", "twice-0003")
    finally:
        sb.fake_rex()
    assert "resumed 'Retried'" in sb.ok("resume", "twice-0003"), "retried at once after a failure"
    assert len(sb.starts("twice-0003")) == 1


def check_tmux_resume_opens_a_new_window(sb):
    # A folder and a title that would be trouble in a shell, and "#(...)", which a real tmux would
    # run unless the # is doubled (the fake cannot show that part: it only records the arguments).
    # A last ; would end the tmux command; #[...] is a style and must stay as it is.
    folder = os.path.join(sb.work, "it's a #[b]#(touch pwned) dir;")
    os.makedirs(folder)
    sb.transcript("tmux-0001", "Fix #[b]#(touch pwned) & `id`;", "continue in tmux", cwd=folder)
    out = sb.ok("resume", "tmux-0001", **IN_TMUX)
    assert "in a new tmux window" in out, out
    claude = os.path.join(sb.bin, "claude")
    literal = lambda text: text.replace("#(", "##(")[:-1] + "\\;"
    want = f"new-window -n {literal('Fix #[b]#(touch pwned) & `id`;')} -c {literal(folder)} -- {claude} --resume tmux-0001"
    assert sb.log(sb.tmux_log).splitlines()[-1] == want, sb.log(sb.tmux_log)
    assert "tmux-0001" not in sb.log(sb.rex_log), "inside tmux, Rex is not asked even when REX_BLOCK is set"
    sb.transcript("tmux-0002", "Tmux inside Rex", "tmux is the inner layer")
    assert "in a new tmux window" in sb.ok("resume", "tmux-0002", **{**IN_TMUX, "REX_BLOCK": "block:self"})
    # The setting overrides what the environment says.
    sb.config('[terminal]\nkind = "tmux"\n')
    try:
        sb.transcript("tmux-0003", "Forced tmux", "the config says tmux")
        assert "in a new tmux window" in sb.ok("resume", "tmux-0003")
        sb.config('[terminal]\nkind = "screen"\n')
        assert "must be one of: auto, tmux, rex, plain" in sb.refused("ls")
    finally:
        sb.config(None)


def check_tmux_open_and_close_use_the_hosting_pane_never_its_own(sb):
    p, kids = sb.live_session("tmux-0004", "Tmux resident")
    out = sb.ok("open", "tmux-0004", **IN_TMUX)
    assert "jumped to 'Tmux resident'" in out, out
    assert sb.log(sb.tmux_log).splitlines()[-1] == "switch-client -t %5", sb.log(sb.tmux_log)
    assert all(alive(x) for x in (p.pid, *kids)), "open only jumps"
    # It was started from the shell in %5: close stops it and leaves that pane alone.
    kills = sb.log(sb.tmux_log).count("kill-pane")
    out = sb.ok("close", "tmux-0004", **IN_TMUX)
    assert gone([p.pid, *kids]), "the session and its children must be stopped"
    assert out.strip() == "closed: stopped 3 processes; its tmux shell pane stays open", out
    assert sb.log(sb.tmux_log).count("kill-pane") == kills, "a shell's pane is never killed"
    # A pane whose own program is the session (as after a resume into a new window) is killed.
    o, okids = sb.live_session("tmux-0006", "Tmux window of its own")
    sb.pane_program(o.pid)
    try:
        assert "jumped to" in sb.ok("open", "tmux-0006", **IN_TMUX), "open is unchanged"
        out = sb.ok("close", "tmux-0006", **IN_TMUX)
    finally:
        sb.pane_program()
    assert gone([o.pid, *okids]), "the session and its children must be stopped"
    assert "closed its tmux pane" in out, out
    log = sb.log(sb.tmux_log).splitlines()
    assert "kill-pane -t %5" in log, log
    assert not [l for l in log if l.endswith(" %1")], f"focal's own pane is never switched to or killed: {log}"
    assert sb.table()["tmux-0004"]["closed"]
    # Inside tmux but with no TMUX_PANE focal cannot tell which pane is its own: it touches none.
    q, qkids = sb.live_session("tmux-0005", "Tmux stranger")
    blind = {**IN_TMUX, "TMUX_PANE": ""}
    assert f"is running (pid {q.pid}" in sb.ok("open", "tmux-0005", **blind)
    out = sb.ok("close", "tmux-0005", **blind)
    assert gone([q.pid, *qkids]) and "no pane to close in this terminal" in out, out
    assert sb.log(sb.tmux_log).splitlines() == log, "tmux was asked nothing"


def check_plain_terminal_prints_the_command_and_starts_nothing(sb):
    folder = os.path.join(sb.work, "it's my project")
    os.makedirs(folder)
    p, kids = sb.live_session("plain-0001", "Plain resident")
    sb.transcript("plain-0001", "Plain resident", "work without panes", cwd=folder)
    # A running session: open says where it is; close stops it and says there was no pane.
    out = sb.ok("open", "plain-0001", **PLAIN)
    assert f"is running (pid {p.pid}" in out and all(alive(x) for x in (p.pid, *kids)), out
    sb.ok("park", "plain-0001", **PLAIN)
    assert gone([p.pid, *kids]) and sb.table()["plain-0001"]["parked"]
    # Parked: resume prints the exact command, on stdout, and nothing else happens.
    logs = lambda: [sb.log(x) for x in (sb.claude_log, sb.rex_log, sb.tmux_log)]
    before, table = logs(), sb.table()
    claude = os.path.join(sb.bin, "claude")
    out = sb.ok("resume", "plain-0001", **PLAIN)
    assert out == f"cd -- '{sb.work}/it'\\''s my project' && {claude} --resume plain-0001\n", out
    assert sb.ok("open", "plain-0001", **PLAIN) == out, "open on a stopped session is a resume"
    assert logs() == before, "nothing was started and no terminal was asked anything"
    assert sb.table() == table and sb.sessions(**PLAIN)["plain-0001"]["state"] == "parked", "it stays parked"
    # The printed line is a working shell command: it lands in the folder and runs claude there.
    script = out.strip().replace(f"{claude} --resume", f"pwd > '{sb.dir}/landed'; {claude} --resume")
    subprocess.run(["sh", "-c", script], env=sb.env(), check=True)
    assert os.path.realpath(open(os.path.join(sb.dir, "landed")).read().strip()) == os.path.realpath(folder)
    assert sb.starts("plain-0001") == ["--resume plain-0001"]
    q, qkids = sb.live_session("plain-0002", "Plain closer")
    out = sb.ok("close", "plain-0002", **PLAIN)
    assert gone([q.pid, *qkids]) and "no pane to close in this terminal" in out, out
    assert sb.log(sb.rex_log) == before[1] and sb.log(sb.tmux_log) == before[2], "a plain terminal is never asked to close a pane"


def _drive(sb, steps, timeout=20, **env):
    """Use the screen through a pseudo-terminal. For each (text, keys) in steps: wait until `text`
    is on the screen, then type `keys`. Afterwards focal gets 10 s to exit by itself.
    Returns (the screen as it was at each step, every byte the terminal received, exit code or None)."""
    pid, fd = pty.fork()
    if pid == 0:
        try:
            os.execve(sb.binary, [sb.binary], sb.env(**env))
        finally:
            os._exit(127)
    got, seen, code = b"", [], None

    def read(seconds):
        nonlocal got
        if select.select([fd], [], [], seconds)[0]:
            try:
                chunk = os.read(fd, 65536)
            except OSError:
                return
            got += chunk
            if b"\x1b[6n" in chunk:  # "where is the cursor?", asked after the editor: answer as a terminal does
                os.write(fd, b"\x1b[1;1R")

    try:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 0, 0))
        for text, keys in steps:
            end = time.time() + timeout
            while text not in _grid(got) and time.time() < end:
                read(0.05)
            size = -1
            while size != len(got):  # the rest of the frame the text came in
                size = len(got)
                read(0.05)
            grid = _grid(got)
            assert text in grid, f"the screen never showed {text!r}:\n{grid.strip()}"
            seen.append(grid)
            os.write(fd, keys)
        end = time.time() + 10
        while code is None and time.time() < end:
            read(0.05)
            done, status = os.waitpid(pid, os.WNOHANG)
            if done:
                code = os.waitstatus_to_exitcode(status)
        read(0.2)
    finally:
        # Whatever happened above, the screen this function started never outlives it.
        if code is None:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)
        os.close(fd)
    return seen, got, code


CTRL_C = b"\x03"  # quits the screen from any view


def _details(title):
    """Steps that open the details of the one session with this title, through search."""
    return [("sessions indexed", b"/"), ("match(es)", title.encode()), ("\n1 match(es)", b"\r")]


def check_doctor_says_whether_focal_can_work_here(sb):
    calls_before = len(sb.model_calls())
    # Healthy, with the harmless cases present: a running session, a reused pid, a dead pid.
    sb.live_session("doc-0001", "Doctor patient")
    sb.live_session("doc-0002", "Doctor reused pid", start_shift=-3600)
    dead = subprocess.Popen(["true"])
    dead.wait()
    with open(os.path.join(sb.home, "sessions", f"{dead.pid}.json"), "w") as fh:
        json.dump({"pid": dead.pid, "sessionId": "doc-0003", "procStart": "2026-01-01T00:00:00Z", "status": "idle"}, fh)
    claude = os.path.join(sb.bin, "claude")
    version = sb.ok("--version").split()[1]
    for env, terminal in ((dict(), "PASS  terminal: Rex (focal's own pane: block:self)"), (IN_TMUX, "PASS  terminal: tmux (focal's own pane: %1)"),
                          (PLAIN, "PASS  terminal: plain (not tmux or Rex): resume prints the command to run"), ({**IN_TMUX, "TMUX_PANE": ""}, "WARN  terminal: tmux, but TMUX_PANE is not set")):
        out = sb.ok("doctor", **env)
        lines = out.splitlines()
        assert not [l for l in lines if l.startswith("FAIL")], out
        assert lines[0] == f"PASS  focal {version} on {'macos' if MAC else 'linux'}", out
        assert [l for l in lines if l.startswith(f"PASS  Claude Code home: {sb.home} (")], out
        assert [l for l in lines if l.startswith("PASS  sessions: ") and "running; " in l], out
        assert f"PASS  claude command: {claude} (9.9.9 (fake Claude Code))" in lines, out
        assert [l for l in lines if l.startswith(terminal)], out
        assert [l for l in lines if l.startswith("PASS  settings: defaults (no file at ")], out
        assert [l for l in lines if l.startswith("PASS  table: ")] and [l for l in lines if l.startswith("PASS  cache: ")], out
        assert bool([l for l in lines if l.startswith("NOTE  Linux: if the system clock is stepped")]) == (not MAC), out
        assert all(l[:6] in ("PASS  ", "WARN  ", "NOTE  ") for l in lines), out
    assert "cannot be shown" not in sb.focal("ls").stderr, "no warning for dead and reused pids"
    # Claude Code changes how it writes the start time: the running session can no longer be matched.
    p, kids = sb.live_session("doc-0004", "Doctor format change")
    path = os.path.join(sb.home, "sessions", f"{p.pid}.json")
    good = open(path).read()
    meta = json.loads(good)
    meta["procStart"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    try:
        # First as a stale file: the session it describes began six hours before this process
        # did, so the pid was reused. That is normal, whatever the file looks like.
        with open(path, "w") as fh:
            json.dump(meta, fh)
        r = sb.focal("doctor")
        assert r.returncode == 0 and not [l for l in r.stdout.splitlines() if l.startswith("FAIL")], r.stdout
        assert "cannot be shown" not in sb.focal("ls").stderr, "a stale session file is not a format change"
        # Now for a session that began when its process did: the same process, an unreadable file.
        meta["startedAt"] = int(time.time() * 1000)
        with open(path, "w") as fh:
            json.dump(meta, fh)
        r = sb.focal("doctor")
        fails = [l for l in r.stdout.splitlines() if l.startswith("FAIL")]
        assert r.returncode == 1 and len(fails) == 1 and "doctor found 1 problem(s)" in r.stderr, r.stdout + r.stderr
        assert fails[0].startswith("FAIL  sessions: 1 of the ") and fails[0].endswith("session files of running processes cannot be read: Claude Code's session files have a format focal does not understand (focal may need an update)"), fails
        # The same thing where it would otherwise go unnoticed: `focal ls` and the screen.
        warning = "1 running session(s) cannot be shown; run `focal doctor`: Claude Code's session files have a format focal does not understand"
        r = sb.focal("ls")
        assert r.returncode == 0 and f"focal: warning: {warning}" in r.stderr and "Doctor format change" not in r.stdout, r.stdout + r.stderr
        assert sb.sessions()["doc-0004"]["state"] == "past", "it cannot be listed as running"
        seen, _, code = _drive(sb, [("sessions indexed", b"g"), ("refreshed", CTRL_C)])
        for screen in seen:  # still there after the status message changed
            assert warning in screen.splitlines()[1], f"the warning has the row under the header:\n{screen.strip()}"
        assert code == 0, code
        assert all(alive(x) for x in (p.pid, *kids)), "a session focal cannot read is never touched"
    finally:
        with open(path, "w") as fh:
            fh.write(good)
    assert sb.sessions()["doc-0004"]["state"] == "running" and "cannot be shown" not in sb.focal("ls").stderr
    seen, _, code = _drive(sb, [("sessions indexed", CTRL_C)])
    assert "focal doctor" not in seen[0] and code == 0, seen[0]
    # No claude command: resume and cards cannot work, and doctor says so.
    r = sb.focal("doctor", FOCAL_CLAUDE=os.path.join(sb.bin, "no-such-claude"))
    fails = [l for l in r.stdout.splitlines() if l.startswith("FAIL")]
    assert r.returncode == 1 and len(fails) == 1 and "not found, so resume and handoff cards will not work" in fails[0], r.stdout
    # Things that are not failures but must not pass either: one WARN each, exit code 0.
    for env, warn in ((dict(FOCAL_CLAUDE="/usr/bin/false"), "WARN  claude command: /usr/bin/false was found but did not run"),
                      (dict(CLAUDE_CONFIG_DIR=os.path.join(sb.dir, "never-run")), "WARN  Claude Code home: "),  # installed, never run: a clean machine
                      ({**IN_TMUX, "FOCAL_TMUX": "/no/such/tmux"}, "WARN  terminal: tmux, but its command `/no/such/tmux` was not found"),
                      (dict(FOCAL_REX="no-such-rex"), "WARN  terminal: Rex, but its command `no-such-rex` was not found")):
        r = sb.focal("doctor", **env)
        lines = r.stdout.splitlines()
        assert r.returncode == 0 and [l for l in lines if l.startswith(warn)] and not [l for l in lines if l.startswith("FAIL")], r.stdout + r.stderr
        assert len([l for l in lines if l.startswith("WARN")]) == 1, r.stdout
    sb.config('[terminal]\nkind = "rex"\n')
    try:
        out = sb.ok("doctor", **PLAIN)
        assert "WARN  terminal: Rex, but REX_BLOCK is not set" in out, out
    finally:
        sb.config(None)
    # A mistake in the settings file is a finding, not a crash; the other checks still run.
    sb.config("[cards]\nenabeld = false\n")
    try:
        r = sb.focal("doctor")
        assert r.returncode == 1 and "FAIL  settings: " in r.stdout and "enabeld" in r.stdout and "PASS  claude command" in r.stdout, r.stdout
    finally:
        sb.config(None)
    assert len(sb.model_calls()) == calls_before, "doctor never runs a model"


def check_doctor_on_a_clean_machine_never_fails(sb):
    """Claude Code installed (a `claude` on PATH) but never run, and focal never run: no Claude
    home, no settings, no table, no cache, and none of focal's path variables. Everything is at
    its default place under an empty HOME."""
    home = os.path.join(sb.dir, "clean-home")
    os.makedirs(home)
    env = {k: v for k, v in sb.env(HOME=home, **PLAIN).items() if k != "CLAUDE_CONFIG_DIR" and not k.startswith("FOCAL_")}
    r = subprocess.run([sb.binary, "doctor"], env=env, capture_output=True, text=True, timeout=60)
    lines = r.stdout.splitlines()
    assert r.returncode == 0 and lines, r.stdout + r.stderr
    assert all(l[:6] in ("PASS  ", "WARN  ", "NOTE  ") for l in lines), r.stdout
    warns = [l for l in lines if l.startswith("WARN")]
    assert len(warns) == 1 and warns[0].startswith(f"WARN  Claude Code home: {home}/.claude does not exist yet (run `claude` once"), r.stdout
    for want in (f"PASS  claude command: {sb.bin}/claude (", "PASS  terminal: plain", f"PASS  settings: defaults (no file at {home}/.config/focal/config.toml",
                 f"PASS  table: none yet (it will be {home}/.config/focal/store.json)", f"PASS  cache: none yet (it will be {home}/.cache/focal/index.json)"):
        assert [l for l in lines if l.startswith(want)], f"missing '{want}' in:\n{r.stdout}"
    assert os.listdir(home) == [], f"doctor only looks; it created {os.listdir(home)}"
    # The other read-only commands agree: an empty list, not an error.
    for args in (["ls"], ["ls", "--json"], ["search", "anything"]):
        r = subprocess.run([sb.binary, *args], env=env, capture_output=True, text=True, timeout=60)
        assert r.returncode == 0, f"`focal {' '.join(args)}` on a clean machine: {r.stderr.strip()}"


def check_installer_verifies_then_installs_by_rename(sb):
    """install.sh against a release folder made from this binary by scripts/package.sh (the
    release workflow's own packaging). Nothing is downloaded from the network."""
    version = sb.ok("--version").split()[1]
    cpu = {"arm64": "aarch64", "aarch64": "aarch64", "x86_64": "x86_64", "amd64": "x86_64"}[platform.machine()]
    target = f"{cpu}-apple-darwin" if MAC else f"{cpu}-unknown-linux-musl"
    rel = os.path.join(sb.dir, "releases")
    places = [os.path.join(rel, "latest", "download"), os.path.join(rel, "download", f"v{version}")]
    archive = f"focal-{version}-{target}.tar.gz"

    def publish(damage=None):
        for d in places:
            subprocess.run(["sh", os.path.join(ROOT, "scripts", "package.sh"), sb.binary, version, target, d], check=True, capture_output=True)
            with open(os.path.join(d, archive), "rb") as fh:
                data = fh.read()
            with open(os.path.join(d, "SHA256SUMS"), "w") as fh:  # as `sha256sum focal-*.tar.gz` writes it
                fh.write(f"{'0' * 64}  focal-{version}-other-target.tar.gz\n{hashlib.sha256(data).hexdigest()}  {archive}\n")
            if damage:
                damage(d, data)

    dest = os.path.join(sb.dir, "installed")
    home = os.path.join(sb.dir, "installer-home")
    os.makedirs(home, exist_ok=True)

    def install(*args, path=None, **extra):
        env = {"HOME": home, "PATH": path or "/usr/bin:/bin:/usr/sbin:/sbin", "TMPDIR": sb.tmp, "FOCAL_BASE_URL": "file://" + rel, "FOCAL_INSTALL_DIR": dest, **extra}
        return subprocess.run(["sh", os.path.join(ROOT, "install.sh"), *args], env=env, capture_output=True, text=True, timeout=60)

    def installed_version():
        return subprocess.run([os.path.join(dest, "focal"), "--version"], env={"HOME": home, "PATH": "/usr/bin:/bin"}, capture_output=True, text=True).stdout.strip()

    publish()
    r = install()
    assert r.returncode == 0, r.stderr
    assert f"installed focal {version} ({target}) as {dest}/focal" in r.stdout and "focal doctor" in r.stdout, r.stdout
    assert f"{dest} is not on your PATH" in r.stdout and f'export PATH="{dest}:$PATH"' in r.stdout, r.stdout
    assert installed_version() == f"focal {version}" and os.listdir(dest) == ["focal"], (installed_version(), os.listdir(dest))
    assert stat.S_IMODE(os.stat(os.path.join(dest, "focal")).st_mode) == 0o755
    # Over an existing focal: a new file renamed into place (a new inode), never written in place.
    before = os.stat(os.path.join(dest, "focal")).st_ino
    for args, extra in (([version], {}), (["v" + version], {}), ([], {"FOCAL_VERSION": version})):
        r = install(*args, path=f"{dest}:/usr/bin:/bin:/usr/sbin:/sbin", **extra)
        assert r.returncode == 0 and f"{dest} is on your PATH. Next: focal doctor" in r.stdout, r.stdout + r.stderr
    assert os.stat(os.path.join(dest, "focal")).st_ino != before and installed_version() == f"focal {version}"
    # Refusals. Each leaves what is installed exactly as it was and no stray file beside it.
    with open(os.path.join(dest, "focal"), "w") as fh:
        fh.write("the focal that was here before\n")

    def refused(why, *args, **kw):
        r = install(*args, **kw)
        assert r.returncode != 0 and why in r.stderr and "installed focal" not in r.stdout, f"wanted a refusal with {why!r}: {r.stdout}{r.stderr}"
        assert os.listdir(dest) == ["focal"] and open(os.path.join(dest, "focal")).read() == "the focal that was here before\n", os.listdir(dest)

    refused("could not download", "9.9.9")
    refused("is not a version", "../../etc")
    refused("only https:// addresses are used", FOCAL_BASE_URL="http://example.invalid/releases")
    r = subprocess.run(["sh", os.path.join(ROOT, "install.sh")], env={"PATH": "/usr/bin:/bin", "FOCAL_BASE_URL": "file://" + rel}, capture_output=True, text=True, timeout=60)
    assert r.returncode != 0 and "HOME is not set" in r.stderr, r.stdout + r.stderr
    fake = os.path.join(sb.dir, "other-os")
    os.makedirs(fake, exist_ok=True)
    for name, answer, why in (("FreeBSD", "x86_64", "unsupported system 'FreeBSD'"), ("Linux", "riscv64", "unsupported processor 'riscv64'")):
        with open(os.path.join(fake, "uname"), "w") as fh:
            fh.write(f"#!/bin/sh\ncase \"$1\" in -m) echo {answer};; *) echo {name};; esac\n")
        os.chmod(os.path.join(fake, "uname"), 0o755)
        refused(why, path=f"{fake}:/usr/bin:/bin:/usr/sbin:/sbin")

    def corrupt(d, data):  # one byte of the archive changed after the checksums were written
        with open(os.path.join(d, archive), "wb") as fh:
            fh.write(data[:-20] + bytes([data[-20] ^ 0xFF]) + data[-19:])

    publish(corrupt)
    refused("checksum mismatch")
    publish(lambda d, _: os.remove(os.path.join(d, "SHA256SUMS")))
    refused("could not download")  # no checksums, no install
    publish(lambda d, _: open(os.path.join(d, "SHA256SUMS"), "w").write(f"{'0' * 64}  focal-{version}-other-target.tar.gz\n"))
    refused(f"this release has no build for {target}")
    # The build listed twice (which hash would count?), and a release that lists another version.
    def other_version(d, _):
        sums = os.path.join(d, "SHA256SUMS")
        line = open(sums).read().splitlines()[-1].replace(f"focal-{version}-", "focal-9.9.8-")
        with open(sums, "w") as fh:
            fh.write(line + "\n")

    publish(lambda d, _: open(os.path.join(d, "SHA256SUMS"), "a").write(f"{'1' * 64}  {archive}\n"))
    refused(f"lists the build for {target} 2 times")
    publish(other_version)
    refused(f"asked for {version}, but that release lists focal-9.9.8-{target}.tar.gz", version)
    # Where focal should go there is a folder of that name: said so, and left alone.
    publish()
    os.remove(os.path.join(dest, "focal"))
    os.makedirs(os.path.join(dest, "focal", "kept"))
    r = install()
    assert r.returncode != 0 and f"{dest}/focal is a folder" in r.stderr and os.listdir(os.path.join(dest, "focal")) == ["kept"], r.stdout + r.stderr
    shutil.rmtree(os.path.join(dest, "focal"))
    with open(os.path.join(dest, "focal"), "w") as fh:
        fh.write("the focal that was here before\n")
    # No tool to check with: fail closed. Everything else the installer needs is still there.
    tools = os.path.join(sb.dir, "no-sha")
    os.makedirs(tools, exist_ok=True)
    for tool in ("sh", "uname", "curl", "mktemp", "grep", "head", "cut", "tar", "gzip", "mkdir", "cp", "chmod", "mv", "rm"):
        found = shutil.which(tool, path="/usr/bin:/bin")
        assert found, f"this machine has no {tool}"
        if not os.path.exists(os.path.join(tools, tool)):
            os.symlink(found, os.path.join(tools, tool))
    publish()
    refused("cannot verify the download", path=tools)
    r = install()
    assert r.returncode == 0 and installed_version() == f"focal {version}", "and a good release installs again: " + r.stderr


def check_opening_an_artifact_uses_the_systems_opener(sb):
    """⏎ on an artifact in a session's details: a link goes to the opener as it is; a file is shown
    in its folder (macOS `open -R FILE`, elsewhere `xdg-open FOLDER`). The opener here is a fake."""
    log = os.path.join(sb.dir, "opener.log")
    opener = "open" if MAC else "xdg-open"
    sb._script(opener, f"""printf '%s\\n' "$*" >> '{log}'""")
    # focal does not count files under the temp folders as artifacts, and the sandbox lives in one,
    # so the transcript names the file by a path that does not begin like a temp folder ("/./…").
    made = "/." + os.path.join(sb.work, "made by the session.txt")
    with open(made, "w") as fh:
        fh.write("x\n")
    sb.transcript("open-0001", "Opossum artifacts", "make a file and a pull request", pr=True)
    with open(os.path.join(sb.home, "projects", "-sandbox", "open-0001.jsonl"), "a") as fh:
        fh.write(json.dumps({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "w1", "name": "Write", "input": {"file_path": made, "content": "x"}}]}}) + "\n")
        fh.write(json.dumps({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "w1", "content": "File created"}]}, "toolUseResult": {"type": "create", "filePath": made, "content": "x"}}) + "\n")
    assert sb.sessions()["open-0001"]["artifacts"] == 2, sb.sessions()["open-0001"]
    down = b"\x1b[B"
    try:
        for presses in (1, 2):
            seen, _, code = _drive(sb, _details("Opossum artifacts") + [("At a glance", down * presses + b"\r"), ("opened ", CTRL_C)], **PLAIN)
            assert code == 0 and len(sb.log(log).splitlines()) == presses, sb.log(log)
        asked = sb.log(log).splitlines()
        link, shown = "https://github.com/acme/app/pull/7", f"-R {made}" if MAC else os.path.dirname(made)
        tidy = lambda a: a if a == link else "-R " + os.path.normpath(a[3:]) if a.startswith("-R ") else os.path.normpath(a)
        assert sorted(map(tidy, asked)) == sorted(map(tidy, [link, shown])), f"the opener was asked for {asked}, not {[link, shown]}"
        shown = next(a for a in asked if a != link)
        # A file that is gone is said so, and the opener is not run.
        os.remove(made)
        presses = asked.index(shown) + 1
        seen, _, code = _drive(sb, _details("Opossum artifacts") + [("At a glance", down * presses + b"\r"), ("not a link or an existing file", CTRL_C)], **PLAIN)
        assert code == 0 and sb.log(log).splitlines() == asked, sb.log(log)
    finally:
        os.remove(os.path.join(sb.bin, opener))
    # No opener on this machine: a clear message, nothing else. (Not tried where a real one exists.)
    if not shutil.which(opener, path="/usr/bin:/bin:/usr/sbin:/sbin"):
        seen, _, code = _drive(sb, _details("Opossum artifacts") + [("At a glance", down * (asked.index(link) + 1) + b"\r"), (f"could not run {opener}", CTRL_C)], **PLAIN)
        assert code == 0, code


def check_a_fresh_install_spends_no_tokens_unasked(sb):
    assert not os.path.exists(os.path.join(sb.dir, "config.toml")), "this check needs a sandbox with no settings file"
    assert "cards.on_open      = false\ncards.on_park      = false" in sb.ok("config")
    calls = lambda: len(sb.model_calls())
    before = calls()
    # Parking.
    p, kids = sb.live_session("fresh-0001", "Fresh park")
    assert sb.ok("park", "fresh-0001").startswith("parked"), "parked, and no card promised"
    assert gone([p.pid, *kids]) and sb.table()["fresh-0001"]["parked"] and not sb.table()["fresh-0001"]["summary"]
    # Opening a session's details in the screen: the free "At a glance" block explains it, and a
    # hint says how to get a card.
    sb.transcript("fresh-0002", "Quokka inventory", "count the quokkas")
    seen, _, code = _drive(sb, _details("Quokka inventory") + [("(none yet: press s to write one.", CTRL_C)])
    detail = seen[-1]
    assert "At a glance" in detail and "Asked:    count the quokkas" in detail, detail
    assert "set on_open or on_park under [cards] in the settings file" in detail, detail
    assert code == 0, code
    sb.ok("doctor")
    time.sleep(0.5)
    assert calls() == before, f"a fresh install made {calls() - before} model call(s) nobody asked for"
    assert not sb.table().get("fresh-0002", {}).get("summary")
    # Asked for: one card, one call.
    assert "handoff card written" in sb.ok("card", "fresh-0002")
    assert calls() == before + 1 and sb.table()["fresh-0002"]["summary"].startswith("What: sandbox card")
    # Turned on in the settings file, the automatic cards are back: the same steps now write one.
    sb.config("[cards]\non_open = true\non_park = true\n")
    try:
        sb.transcript("fresh-0003", "Wombat census", "count the wombats")
        before = calls()
        seen, _, code = _drive(sb, _details("Wombat census") + [("What: sandbox card", CTRL_C)])
        assert code == 0 and calls() == before + 1, (code, calls() - before)
        # The FOCAL_AUTO_CARD variable was removed: the settings file alone decides.
        sb.transcript("fresh-0004", "Numbat survey", "count the numbats")
        seen, _, code = _drive(sb, _details("Numbat survey") + [("What: sandbox card", CTRL_C)], FOCAL_AUTO_CARD="0")
        assert code == 0 and calls() == before + 2, (code, calls() - before)
    finally:
        sb.config(None)


def check_plain_terminal_resume_in_the_screen_leaves_it_and_prints_the_command(sb):
    folder = os.path.join(sb.work, "a plain folder")
    os.makedirs(folder)
    sb.transcript("plain-0003", "Okapi migration", "move the okapis", cwd=folder)
    logs = lambda: [sb.log(x) for x in (sb.claude_log, sb.rex_log, sb.tmux_log)]
    before, table = logs(), sb.table()
    # Details, then r. focal restores the terminal, prints the command and exits with 0.
    seen, raw, code = _drive(sb, _details("Okapi migration") + [("At a glance", b"r")], **PLAIN)
    assert code == 0, f"the screen should have left by itself with 0, got {code}"
    assert "\x1b[?1049l" in raw.decode("utf-8", "replace"), "it left the full-screen mode it had entered"
    after = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", raw.decode("utf-8", "replace").rsplit("\x1b[?1049l", 1)[1])
    lines = [l for l in re.split(r"[\r\n]+", after) if l.strip()]
    claude = os.path.join(sb.bin, "claude")
    command = f"cd -- '{folder}' && {claude} --resume plain-0003"
    assert lines and lines[-1] == command, f"the last line must be the whole command, got: {lines}"
    assert len(command) > 100, "longer than the message line it used to be cut off in"
    assert sb.ok("resume", "plain-0003", **PLAIN) == command + "\n", "the same line `focal resume` prints"
    assert logs() == before and sb.table() == table, "nothing was started and nothing recorded"
    assert sb.sessions(**PLAIN)["plain-0003"]["state"] == "past", "its state did not change"
    # In tmux the same key opens a window and the screen stays (it is left with Ctrl-C here).
    sb.transcript("plain-0004", "Tapir handover", "hand over the tapirs")
    seen, raw, code = _drive(sb, _details("Tapir handover") + [("At a glance", b"r"), ("in a new tmux window", CTRL_C)], **IN_TMUX)
    assert code == 0 and sb.starts("plain-0004") == [f"new-window -n Tapir handover -c {sb.work} -- {claude} --resume plain-0004"], sb.starts("plain-0004")


def check_notes_that_cannot_be_saved_are_kept_privately(sb):
    sb.transcript("note-0001", "Echidna notes", "write about echidnas")
    notes = os.path.join(sb.dir, "notes")  # next to the cache, which the sandbox keeps in its own folder
    # The editor exits with an error (Vim's :cq): nothing is saved, the text is kept.
    seen, _, code = _drive(sb, _details("Echidna notes") + [("At a glance", b"n"), ("your text is kept in", CTRL_C)], VISUAL="false")
    assert code == 0 and not sb.table().get("note-0001", {}).get("note"), "nothing saved"
    kept = os.listdir(notes)
    assert len(kept) == 1, kept
    path = os.path.join(notes, kept[0])
    assert stat.S_IMODE(os.stat(path).st_mode) == 0o600 and stat.S_IMODE(os.stat(notes).st_mode) == 0o700, "the kept text is readable only by its owner"
    assert "everything below this line is reference only" in open(path).read()
    os.remove(path)
    # An editor that works (`true` changes nothing): saved, and no working file is left behind.
    seen, _, code = _drive(sb, _details("Echidna notes") + [("At a glance", b"n"), ("notes saved", CTRL_C)])
    assert code == 0 and os.listdir(notes) == [], os.listdir(notes)


def check_a_terminal_that_does_not_answer_cannot_freeze_the_screen(sb):
    p, kids = sb.live_session("slow-0001", "Sloth audit")
    sb._script("tmux", "sleep 8")
    try:
        # c asks tmux where the session is. tmux hangs: after about 2 s the dialog opens anyway,
        # and promises nothing about a pane (6 s is the most this waits for it).
        started = time.time()
        seen, _, code = _drive(sb, _details("Sloth audit") + [("At a glance", b"c"), ("Close 'Sloth audit' as done?", CTRL_C)], timeout=6, **IN_TMUX)
        took = time.time() - started
    finally:
        sb.fake_tmux()
    dialog = " ".join(seen[-1].split())
    assert "It stops the session." in dialog and "pane" not in dialog.split("Close 'Sloth audit'")[1].split("y = yes")[0], dialog
    assert code == 0 and all(alive(x) for x in (p.pid, *kids)), "nothing was confirmed, so nothing was stopped"
    return f"dialog open and screen left in {took:.1f} s with tmux hanging"


def check_cards_follow_the_config(sb):
    sb.transcript("card-0001", "Card subject", "summarise me")
    calls = lambda: len(sb.model_calls())
    before = calls()
    assert "handoff card written" in sb.ok("card", "card-0001")
    assert calls() == before + 1 and sb.table()["card-0001"]["summary"].startswith("What: sandbox card")
    try:
        # Another model.
        sb.config('[cards]\nmodel = "sonnet"\n')
        sb.transcript("card-0002", "Second subject", "summarise me too")
        sb.ok("card", "card-0002")
        assert "--model sonnet" in sb.model_calls()[-1], sb.model_calls()[-1]
        # A custom command: no Claude call at all.
        sb.config("[cards]\ncommand = 'grep -c \"Started with: local please\" | sed \"s/^/local-model saw digest x/\"'\n")
        sb.transcript("card-0003", "Local subject", "local please")
        before = calls()
        sb.ok("card", "card-0003")
        assert sb.table()["card-0003"]["summary"] == "local-model saw digest x1" and calls() == before
        # Turned off: refused, and nothing is called.
        sb.config("[cards]\nenabled = false\n")
        assert "turned off" in sb.refused("card", "card-0001")
        assert calls() == before
        # A mistake in the file stops focal before it does anything.
        sb.config("[cards]\nenabeld = false\n")
        err = sb.refused("ls")
        assert "enabeld" in err and "config.toml" in err, err
    finally:
        sb.config(None)


def check_parking_with_cards_off_calls_no_model(sb):
    sb.config("[cards]\nenabled = false\n")
    try:
        p, kids = sb.live_session("quiet-0001", "Quiet park")
        before = len(sb.model_calls())
        sb.ok("park", "quiet-0001")
        assert gone([p.pid, *kids]), "the session and its children must be stopped"
        assert sb.table()["quiet-0001"]["parked"] and not sb.table()["quiet-0001"]["summary"]
        assert len(sb.model_calls()) == before, "cards are off: no model call"
    finally:
        sb.config(None)


def check_failed_save_never_stops_a_session(sb):
    p, kids = sb.live_session("nosave-001", "Unsavable")
    # A folder that can be read but not written: the table loads (empty) but cannot be saved.
    readonly = os.path.join(sb.dir, "readonly")
    os.makedirs(readonly)
    os.chmod(readonly, 0o555)
    try:
        err = sb.refused("park", "nosave-001", FOCAL_STORE=os.path.join(readonly, "store.json"))
        assert err.startswith("focal: not saved"), err
        time.sleep(0.5)
        assert all(alive(x) for x in (p.pid, *kids)), "a session that could not be recorded keeps running"
        # A table that cannot even be read stops focal before it does anything.
        blocker = os.path.join(sb.dir, "blocker")
        open(blocker, "w").write("x")
        err = sb.refused("park", "nosave-001", FOCAL_STORE=os.path.join(blocker, "store.json"))
        assert "cannot read" in err, err
        assert all(alive(x) for x in (p.pid, *kids))
    finally:
        os.chmod(readonly, 0o755)


def check_two_instances_keep_each_others_edits(sb):
    sb.config("[cards]\ncommand = 'sleep 0.4; echo concurrent-card'\n")
    try:
        ids = [f"both-000{i}" for i in range(4)]
        for sid in ids:
            sb.transcript(sid, f"Concurrent {sid}", "write my card")
        running = [subprocess.Popen([sb.binary, "card", sid], env=sb.env(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) for sid in ids]
        try:
            results = [(p.wait(timeout=60), p.stderr.read()) for p in running]
        finally:
            for p in running:
                if p.poll() is None:
                    p.kill()
                    p.wait()
        assert all(rc == 0 for rc, _ in results), results
        table = sb.table()
        missing = [sid for sid in ids if table.get(sid, {}).get("summary") != "concurrent-card"]
        assert not missing, f"edits lost between instances: {missing}"
        assert not [f for f in os.listdir(sb.dir) if f.endswith(".lock")], "no lock file left behind"
    finally:
        sb.config(None)


def check_files_are_private_and_claude_home_is_untouched(sb):
    sb.transcript("priv-0001", "Private", "x")

    def snapshot():
        seen = {}
        for base, _, files in os.walk(sb.home):
            for f in files:
                st = os.stat(os.path.join(base, f))
                seen[os.path.join(base, f)] = (st.st_mtime_ns, st.st_size)
        return seen

    before = snapshot()
    sb.ok("card", "priv-0001")
    sb.ok("ls")
    sb.ok("search", "private")
    assert snapshot() == before, "focal must never write inside the Claude home"
    for path in (sb.store, os.path.join(sb.dir, "index.json")):
        mode = stat.S_IMODE(os.stat(path).st_mode)
        assert mode == 0o600, f"{os.path.basename(path)} is {oct(mode)}, expected 0600"


# A transcript far larger than any real one. The old reader held all of it in memory (more than
# its size) on the screen's own thread; these limits are far below that and far above the new one.
LARGE_MB = int(os.environ.get("FOCAL_E2E_LARGE_MB", "400"))
# On a shared CI runner (CI is set) the machine is slow and noisy: wall-clock limits are reported
# as warnings there, and the file may be smaller. Memory limits fail everywhere.
CI = bool(os.environ.get("CI"))
LARGE_MIN_MB = 100 if CI else 200
LARGE_PEAK_KB = 64 * 1024      # peak memory of any focal run while that file exists
LARGE_APPEND_SECS = 0.15       # `focal ls` after one more exchange was appended (old reader: 0.33 s or more)
LARGE_QUIT_SECS = 0.15         # from pressing q, while the screen is still indexing, to exit (old: 0.35 s or more)


def _in_time(sb, ok, message):
    """A wall-clock limit: a failure on a developer's machine, a warning on a CI runner."""
    if not ok:
        if not CI:
            raise AssertionError(message)
        sb.warnings.append(message)


def _peak_kb(pid, usage=None):
    """Peak resident memory of a focal process, in KB. macOS reports it when the process ends.
    Linux's figure at that point still includes the Python process focal was forked from, so
    there the kernel's own high-water mark is read while focal runs (0 once it is gone)."""
    if MAC:
        return usage.ru_maxrss // 1024 if usage else 0
    try:
        with open(f"/proc/{pid}/status") as fh:
            return next((int(line.split()[1]) for line in fh if line.startswith("VmHWM:")), 0)
    except OSError:
        return 0


def _measured(sb, *args):
    """Run focal to completion: (stdout, seconds, peak resident memory in KB)."""
    out_path, err_path = os.path.join(sb.tmp, "measured.out"), os.path.join(sb.tmp, "measured.err")
    with open(out_path, "w") as out, open(err_path, "w") as err:
        start = time.perf_counter()
        p = subprocess.Popen([sb.binary, *args], env=sb.env(), stdout=out, stderr=err)
        done, peak = 0, 0
        while not done:
            peak = max(peak, _peak_kb(p.pid))
            # macOS: wait for the end. Linux: keep sampling the high-water mark until then.
            done, status, usage = os.wait4(p.pid, 0 if MAC else os.WNOHANG)
            if not done:
                time.sleep(0.001)
        secs = time.perf_counter() - start
        p.returncode = os.waitstatus_to_exitcode(status)
    assert p.returncode == 0, f"`focal {' '.join(args)}` failed ({p.returncode}): {open(err_path).read().strip()}"
    peak = max(peak, _peak_kb(p.pid, usage))
    assert peak > 0, "could not measure memory"
    return open(out_path).read(), secs, peak


def _grid(raw, rows=40, cols=140):
    """What a terminal shows after `raw` was written to it. focal redraws only the cells that
    changed, so the raw bytes rarely hold a whole phrase; this follows the cursor moves instead."""
    import re
    cells = [[" "] * cols for _ in range(rows)]
    r = c = 0
    for m in re.finditer(r"\x1b\[([0-9;?]*)([A-Za-z])|\x1b[^\[]|([^\x1b])", raw.decode("utf-8", "replace")):
        args, command, char = m.groups()
        if command == "H":
            r, c = [int(n or 1) - 1 for n in (args.split(";") + ["1"])[:2]]
        elif command == "J":
            cells = [[" "] * cols for _ in range(rows)]
        elif char and char >= " ":
            if r < rows and c < cols:
                cells[r][c] = char
            c += 1
    return "\n".join("".join(row) for row in cells)


def _screen_until(sb, wait_for, timeout):
    """Open the screen in a pseudo-terminal, wait until `wait_for` is drawn, press q.
    Returns (the screen, seconds until wait_for showed or None, seconds from q to exit or None, peak KB)."""
    pid, fd = pty.fork()
    if pid == 0:
        try:
            os.execve(sb.binary, [sb.binary], sb.env())
        finally:
            os._exit(127)
    got, reaped = b"", False

    def read(seconds):
        nonlocal got
        if select.select([fd], [], [], seconds)[0]:
            try:
                got += os.read(fd, 65536)
            except OSError:
                pass

    try:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 0, 0))
        start, shown = time.perf_counter(), None
        while shown is None and time.perf_counter() - start < timeout:
            seen = len(got)
            read(0.01)
            if len(got) > seen and wait_for in _grid(got):
                shown = time.perf_counter() - start
        at_key, peak = _grid(got), _peak_kb(pid)
        os.write(fd, b"q")
        pressed, quit_secs = time.perf_counter(), None
        while quit_secs is None and time.perf_counter() - pressed < 10:
            read(0.005)
            done, status, usage = os.wait4(pid, os.WNOHANG)
            if done:
                reaped = True
                assert os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0, f"the screen did not exit cleanly (wait status {status})"
                quit_secs, peak = time.perf_counter() - pressed, max(peak, _peak_kb(pid, usage))
    finally:
        # Whatever happened above, the screen this function started never outlives it.
        if not reaped:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            peak_at_kill = _peak_kb(pid, os.wait4(pid, 0)[2])
        os.close(fd)
    if quit_secs is None:
        peak = max(peak, peak_at_kill)
    assert peak > 0, "could not measure memory"
    return at_key, shown, quit_secs, peak


def check_large_transcript_is_cheap_and_never_blocks_the_screen(sb):
    assert LARGE_MB >= LARGE_MIN_MB, f"FOCAL_E2E_LARGE_MB={LARGE_MB} is too small: under {LARGE_MIN_MB} MB the file is read too quickly for the limits to mean anything"
    sid = "large-0001"
    path = os.path.join(sb.home, "projects", "-sandbox", f"{sid}.jsonl")
    index = os.path.join(sb.dir, "index.json")
    ts = time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() - 3600))
    body = "value = compute(previous)  # one line of a generated file\n" * 1500

    def exchange(ask):
        """A prompt, a file written (the file body appears twice, as in real transcripts), and a
        prompt with a pasted image: about 300 KB, of which focal needs a few hundred bytes."""
        recs = [
            {"type": "user", "origin": {"kind": "human"}, "message": {"content": ask}, "sessionId": sid, "cwd": sb.work, "timestamp": ts},
            {"type": "assistant", "timestamp": ts, "message": {"content": [{"type": "thinking", "thinking": body[:20000]}, {"type": "text", "text": "Writing the module."},
                                                                           {"type": "tool_use", "id": "w1", "name": "Write", "input": {"file_path": "/srv/app/module.py", "content": body}}]}},
            {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "w1", "content": "File created"}]}, "toolUseResult": {"type": "create", "filePath": "/srv/app/module.py", "content": body}},
            {"type": "user", "origin": {"kind": "human"}, "timestamp": ts, "message": {"content": [{"type": "text", "text": "match this screenshot"}, {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD" * 25000}}]}},
        ]
        return "".join(json.dumps(r) + "\n" for r in recs).encode()

    block = exchange("write the next module")
    rounds = LARGE_MB * 1024 * 1024 // len(block) + 1
    try:
        with open(path, "wb") as fh:
            fh.write((json.dumps({"type": "ai-title", "aiTitle": "Leviathan", "sessionId": sid}) + "\n").encode())
            for _ in range(rounds):
                fh.write(block)
        size_mb = os.path.getsize(path) / 1048576

        # 1. First index, nothing cached: complete and correct, in a fraction of the file's size.
        if os.path.exists(index):
            os.remove(index)
        out, first_secs, first_kb = _measured(sb, "ls", "--json")
        assert first_kb < LARGE_PEAK_KB, f"first index of {size_mb:.0f} MB peaked at {first_kb / 1024:.0f} MB (limit {LARGE_PEAK_KB // 1024})"
        row = {s["id"]: s for s in json.loads(out)["sessions"]}[sid]
        assert (row["name"], row["turns"], row["artifacts"]) == ("Leviathan", rounds * 2, 1), row

        # 2. One more exchange: only the new lines are read.
        best = None
        for attempt in range(3):
            with open(path, "ab") as fh:
                fh.write(exchange(f"appended request {attempt}"))
            out, secs, kb = _measured(sb, "ls", "--json")
            row = {s["id"]: s for s in json.loads(out)["sessions"]}[sid]
            assert row["turns"] == (rounds + attempt + 1) * 2, f"the appended turn must show: {row}"
            assert kb < LARGE_PEAK_KB, f"re-reading after an append peaked at {kb / 1024:.0f} MB (limit {LARGE_PEAK_KB // 1024})"
            best = secs if best is None else min(best, secs)
        _in_time(sb, best < LARGE_APPEND_SECS, f"`focal ls` after an append took {best:.2f} s (limit {LARGE_APPEND_SECS})")

        # 3. The screen, nothing cached: it draws at once, reports when the file has been read,
        #    and never holds anything like the file in memory.
        if os.path.exists(index):
            os.remove(index)
        text, listed, quit_secs, screen_kb = _screen_until(sb, "sessions indexed", 120)
        assert listed is not None, f"the screen never reported that indexing finished:\n{text.strip()}"
        assert quit_secs is not None, "q did not close the screen within 10 s"
        _in_time(sb, quit_secs < 1, f"q took {quit_secs:.2f} s (limit 1)")
        assert screen_kb < LARGE_PEAK_KB, f"the screen peaked at {screen_kb / 1024:.0f} MB while indexing {size_mb:.0f} MB (limit {LARGE_PEAK_KB // 1024})"
        if screen_kb > RAM_BUDGET_KB:
            sb.warnings.append(f"budget RAM while indexing {size_mb:.0f} MB: {screen_kb / 1024:.1f} MB is over the limit of {RAM_BUDGET_KB // 1024}")

        # 4. The screen answers keys while it is still indexing: q right after the first frame.
        os.remove(index)
        #    Up to three tries, each with nothing cached, so one slow moment on a busy machine
        #    does not fail the run; a screen that waits for the file is slow on every try.
        tries = []
        for _ in range(3):
            if os.path.exists(index):
                os.remove(index)
            text, shown, quit_secs, _ = _screen_until(sb, "indexing transcripts", 20)
            assert shown is not None, f"the first frame never said it was indexing:\n{text.strip()}"
            assert quit_secs is not None, "q did not close the screen within 10 s"
            if "sessions indexed" not in text:  # the key really was pressed while indexing
                tries.append(quit_secs)
                if quit_secs < LARGE_QUIT_SECS:
                    break
        # A small file on a CI runner can be read before the key arrives; then there is nothing to time.
        assert tries or CI, f"{size_mb:.0f} MB was indexed before a key could be pressed, so this run cannot show that the screen stays responsive; use a larger FOCAL_E2E_LARGE_MB"
        busy_quit = min(tries) if tries else None
        _in_time(sb, busy_quit is None or busy_quit < LARGE_QUIT_SECS, f"q while indexing took {busy_quit or 0:.2f} s at best in {len(tries)} tries (limit {LARGE_QUIT_SECS})")
    finally:
        if os.path.exists(path):
            os.remove(path)
    return (f"{size_mb:.0f} MB: first index {first_secs:.2f} s at {first_kb / 1024:.1f} MB peak; after an append {best * 1000:.0f} ms; "
            f"screen {screen_kb / 1024:.1f} MB peak, indexed after {listed:.2f} s; q while indexing " + ("not timed: indexed before the key" if busy_quit is None else f"{busy_quit * 1000:.0f} ms"))


def check_screen_draws_and_budgets(sb):
    sb.transcript("screen-001", "Screen subject", "show me")
    # Start time with the cache built: best of five.
    sb.ok("ls")
    best = min(_timed(sb) for _ in range(5))
    if best > START_BUDGET_MS:
        sb.warnings.append(f"budget start time: {best:.0f} ms is over the limit of {START_BUDGET_MS}")
    # The interactive screen under a pseudo-terminal.
    pid, fd = pty.fork()
    if pid == 0:
        # The forked child must become focal or die: it must never carry on as a second harness.
        try:
            os.execve(sb.binary, [sb.binary], sb.env())
        finally:
            os._exit(127)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 0, 0))
    os.kill(pid, signal.SIGWINCH)
    def drain(seconds):
        """Read what the screen wrote. The terminal must keep being read, or focal's exit blocks."""
        got, end = b"", time.time() + seconds
        while time.time() < end:
            if select.select([fd], [], [], 0.1)[0]:
                try:
                    chunk = os.read(fd, 65536)
                except OSError:
                    break
                if not chunk:
                    break
                got += chunk
        return got

    screen = drain(4)
    rss = int(subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout.strip() or 0)
    os.write(fd, b"q")
    status, deadline = None, time.time() + 8
    while status is None and time.time() < deadline:
        drain(0.2)
        done, st = os.waitpid(pid, os.WNOHANG)
        status = st if done else None
    if status is None:
        os.kill(pid, signal.SIGKILL)
        os.close(fd)
        os.waitpid(pid, 0)
    else:
        os.close(fd)
    text = _grid(screen)
    assert status is not None and os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0, "q must quit the screen cleanly"
    assert "focal" in text and "sessions indexed" in text, "the screen drew its header and status line"
    assert rss > 0, "could not measure memory"
    if rss > RAM_BUDGET_KB:
        sb.warnings.append(f"budget idle RAM: {rss / 1024:.1f} MB is over the limit of {RAM_BUDGET_KB // 1024}")
    return f"start {best:.0f} ms, idle RAM {rss / 1024:.1f} MB"


def _timed(sb):
    t = time.perf_counter()
    sb.ok("ls")
    return (time.perf_counter() - t) * 1000


def parse_args(argv):
    """(binary, keep, only). Unknown flags are an error: a typo must never silently change the run."""
    keep, only, rest, i = False, None, [], 0
    while i < len(argv):
        a = argv[i]
        if a == "--keep":
            keep = True
        elif a == "--only":
            i += 1
            if i >= len(argv):
                raise SystemExit("FAIL  --only needs a check name")
            only = argv[i]
        elif a.startswith("-"):
            raise SystemExit(f"FAIL  unknown option {a} (use: e2e.py [binary] [--keep] [--only NAME])")
        else:
            rest.append(a)
        i += 1
    if len(rest) > 1:
        raise SystemExit(f"FAIL  expected one binary path, got {rest}")
    return (rest[0] if rest else default_binary()), keep, only


def main():
    binary, keep, only = parse_args(sys.argv[1:])
    if not os.path.isfile(binary) or not os.access(binary, os.X_OK):
        print(f"FAIL  no runnable binary at {binary} (run scripts/check.sh first)")
        return 1
    version = subprocess.run([binary, "--version"], capture_output=True, text=True).stdout.strip()
    built = time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(os.path.getmtime(binary)))
    print(f"testing {binary}\n        {version}, built {built}\n", flush=True)
    sb = Sandbox(binary)
    # Ctrl-C and `kill` still clean up the stand-in processes and the sandbox.
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, lambda *_: sys.exit(130))
    checks = [(n[len("check_"):], f) for n, f in globals().items() if n.startswith("check_") and callable(f)]
    failed = skipped = ran = 0
    try:
        for name, fn in checks:
            if only and only not in name:
                continue
            ran += 1
            try:
                note = fn(sb)
                if note == "skipped":
                    skipped += 1
                    print(f"SKIP  {name} (needs live-process support on this platform)", flush=True)
                else:
                    print(f"PASS  {name}" + (f" ({note})" if note else ""), flush=True)
            except AssertionError as exc:
                failed += 1
                print(f"FAIL  {name}: {exc}", flush=True)
            except Exception as exc:  # a crash in a check is a failure, with its type
                failed += 1
                print(f"FAIL  {name}: {type(exc).__name__}: {exc}", flush=True)
    finally:
        sb.cleanup(keep)
    for w in sb.warnings:
        print(f"WARN  {w}")
    print()
    if ran == 0:
        print(f"RESULT: FAIL (no check matches '{only}'; names: {', '.join(n for n, _ in checks)})")
        return 1
    if failed:
        print(f"RESULT: FAIL ({failed} failed, {skipped} skipped, {len(sb.warnings)} warning(s))")
        return 1
    if skipped:
        # Not a failure, but never to be mistaken for a full pass.
        print(f"RESULT: PASS-PARTIAL ({ran - skipped} passed, {skipped} SKIPPED, {len(sb.warnings)} warning(s))")
        return 0
    scope = f"only '{only}': " if only else ""
    print(f"RESULT: PASS ({scope}{ran} checks, {len(sb.warnings)} warning(s))")
    return 0


if __name__ == "__main__":
    sys.exit(main())
