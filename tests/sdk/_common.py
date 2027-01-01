"""Shared result-reporting, logging, and log-polling helpers for tests/sdk/*.py."""

import glob
import os
import re
import sys
import time
import traceback


def _write_result(dir_path, role, res):
    with open(os.path.join(dir_path, f"{role}.result"), "w", encoding="utf-8") as fh:
        fh.write(res)


def put_file(dir_path, name, text):
    p = os.path.join(dir_path, name)
    with open(p + ".tmp", "w", encoding="utf-8") as fh:
        fh.write(text)
    os.replace(p + ".tmp", p)


def read_file(dir_path, name):
    p = os.path.join(dir_path, name)
    if not os.path.exists(p):
        return None
    with open(p, encoding="utf-8") as fh:
        return fh.read()


def wait_for(pred, secs=30, interval=0.3):
    end = time.time() + secs
    while time.time() < end:
        got = pred()
        if got:
            return got
        time.sleep(interval)
    return None


class Harness:
    def __init__(self, dir_path=None, role=None, *, encoding="utf-8"):
        self.dir = dir_path if dir_path is not None else os.environ["PPTEST_DIR"]
        self.role = role if role is not None else sys.argv[1]
        self.encoding = encoding
        self.results = []

    def log(self, *args):
        with open(os.path.join(self.dir, f"{self.role}.log"), "a", encoding=self.encoding) as fh:
            fh.write(" ".join(str(x) for x in args) + "\n")

    def check(self, name, ok, detail=""):
        passed = bool(ok)
        self.results.append(passed)
        self.log("PASS" if passed else "FAIL", name, detail)
        return passed

    def finish(self, *, skipped=False, before_exit=None):
        if skipped:
            res = "skipped"
        elif self.results and all(self.results):
            res = "ok"
        else:
            res = "failed"
        self.log("RESULT", res)
        _write_result(self.dir, self.role, res)
        if before_exit is not None:
            before_exit()
        os._exit(0 if res in ("ok", "skipped") else 1)

    def skip(self, *args):
        self.log("SKIP", *args)
        self.finish(skipped=True)

    def install_excepthook(self, on_crash=None):
        def _crash(kind, value, tb):
            self.log("FAIL exception", "".join(traceback.format_exception(kind, value, tb)))
            if on_crash is not None:
                try:
                    on_crash()
                except Exception:
                    pass
            _write_result(self.dir, self.role, "failed")
            os._exit(1)

        sys.excepthook = _crash

    def peerparty_log(self):
        out = ""
        for path in glob.glob(os.path.join(self.dir, "logs", "**", "*.log"), recursive=True):
            try:
                with open(path, encoding="utf-8", errors="replace") as fh:
                    out += fh.read()
            except OSError:
                pass
        return out

    def from_log(self, pattern, wait=5.0):
        """First regex match for `pattern` in PeerParty's log, once present."""
        end = time.time() + wait
        while True:
            m = re.search(pattern, self.peerparty_log())
            if m or time.time() >= end:
                return m
            time.sleep(0.1)
