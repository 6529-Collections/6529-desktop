"""Validate the page result recorded in a packaged Desktop smoke test."""

import json
import sys
from urllib.parse import urlsplit


def passed(kind, lines):
    marker = kind + " selftest: "
    result = None
    try:
        for line in lines:
            if marker in line:
                result = json.loads(line.split(marker, 1)[1])
        if kind == "bridge":
            return (type(result["pass"]) is int and result["pass"] > 0
                    and type(result["fail"]) is int and result["fail"] == 0
                    and result["failed"] == [])
        if kind != "engine":
            return False
        status = result["status"]
        origin = urlsplit(result["origin"])
        return (result["api"] == "object" and origin.port
                and result["origin"] == f"http://localhost:{origin.port}"
                and status["available"] is True and status["running"] is True
                and status["error"] is None and type(status["apiVersion"]) is int
                and status["apiVersion"] == 1)
    except (KeyError, TypeError, ValueError, AttributeError):
        return False


def test():
    bridge = {"pass": 121, "fail": 0, "failed": []}
    engine = {"available": True, "running": True, "apiVersion": 1, "error": None}

    def report(status):
        return "engine selftest: " + json.dumps({
            "api": "object", "origin": "http://localhost:4321", "status": status,
        })

    assert passed("bridge", ["bridge selftest: " + json.dumps(bridge)])
    for changed in [{"pass": 0}, {"failed": ["updater"]}, {"fail": 1},
                    {"pass": 120, "fail": 1, "failed": ["updater"]}]:
        assert not passed("bridge", ["bridge selftest: " + json.dumps({**bridge, **changed})])
    assert passed("engine", [report(engine)])
    for changed in [{"running": False}, {"available": False}, {"apiVersion": 2}, {"error": "stopped"}]:
        assert not passed("engine", [report(engine), report({**engine, **changed})])
    for kind in ("engine", "bridge"):
        assert not passed(kind, [])
        assert not passed(kind, [kind + " selftest: no answer"])
    print("Desktop smoke test results checked")


if __name__ == "__main__":
    if sys.argv[1:] == ["test"]:
        test()
    elif not passed(sys.argv[1], sys.stdin):
        sys.exit("Missing, invalid or unsuccessful Desktop self-test")
