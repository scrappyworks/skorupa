"""REQ-LOCK-018/024/026/027 with the real skorupa-bridge, real logind and the
service manager's descriptor store."""

import json

DIR = "/run/bridge"
user = "runuser -u alice -- env XDG_RUNTIME_DIR=/run/user/1000 systemctl --user"


def read_log():
    out = machine.succeed(f"cat {DIR}/log 2>/dev/null || true")
    return [json.loads(line) for line in out.splitlines() if line.strip()]


def wait_log(predicate, what):
    for _ in range(120):
        entries = read_log()
        found = [e for e in entries if predicate(e)]
        if found:
            return found
        machine.sleep(1)
    raise Exception(f"timed out waiting for {what}: {entries}")


def inhibitors():
    out = machine.succeed("systemd-inhibit --list --no-legend")
    return [line for line in out.splitlines() if "Skorupa" in line and "delay" in line]


machine.start()
machine.wait_for_unit("systemd-logind.service")
machine.wait_for_unit("user@1000.service")
machine.wait_until_succeeds("loginctl list-sessions --no-legend | grep -q alice")
session = machine.succeed("loginctl list-sessions --no-legend | awk '/alice/{print $1; exit}'").strip()
machine.succeed(f"echo {session} > {DIR}/session")
machine.succeed("systemctl start fake-compositor.service")
machine.wait_until_succeeds(f"test -S {DIR}/comp.sock")

with subtest("the bridge takes the delay inhibitor and the manager stores it"):
    machine.succeed(f"{user} start bridge.service")
    wait_log(lambda e: e.get("order") == "OfferSleepHold" and e["conn"] == 1, "first connection")
    machine.wait_until_succeeds("systemd-inhibit --list --no-legend | grep Skorupa | grep -q delay")
    machine.wait_until_succeeds(f"test \"$({user} show bridge.service -p NFileDescriptorStore --value)\" = 1")
    assert len(inhibitors()) == 1, inhibitors()
    # Held, no sleep in progress: the offered hold ends with a report of its token.
    wait_log(lambda e: e.get("report") == "SleepOver" and e["conn"] == 1 and e["generation"] == 1,
             "the hold report of connection 1")

with subtest("a sleep waits for the acknowledgement of the bridge's own request"):
    machine.succeed("systemctl suspend --no-block")
    first = wait_log(lambda e: e.get("report") == "PrepareForSleep" and e["conn"] == 1, "sleep request 1")[0]["nonce"]
    machine.sleep(2)
    machine.fail(f"test -e {DIR}/suspend")
    assert len(inhibitors()) == 1

with subtest("a bridge killed during the sleep keeps the delay and asks again with a higher nonce"):
    machine.succeed(f"{user} kill --signal=KILL --kill-whom=main bridge.service")
    second = wait_log(lambda e: e.get("report") == "PrepareForSleep" and e["conn"] == 2, "sleep request 2")[0]["nonce"]
    assert second > first, (first, second)
    assert len(inhibitors()) == 1, inhibitors()
    assert machine.succeed(f"{user} show bridge.service -p NFileDescriptorStore --value").strip() == "1"
    machine.fail(f"test -e {DIR}/suspend")

with subtest("an acknowledgement of the old request releases nothing"):
    machine.succeed(f"touch {DIR}/ack-stale")
    wait_log(lambda e: e.get("which") == "ack-stale", "the stale acknowledgement")
    machine.sleep(3)
    assert len(inhibitors()) == 1, inhibitors()
    machine.fail(f"test -e {DIR}/suspend")

with subtest("the acknowledgement of the current request releases both copies and the sleep goes on"):
    machine.succeed(f"touch {DIR}/ack-valid")
    machine.wait_until_succeeds(f"test -e {DIR}/suspend")

with subtest("after the wake the bridge holds an inhibitor again and reports the hold over"):
    machine.wait_until_succeeds("systemd-inhibit --list --no-legend | grep Skorupa | grep -q delay")
    wait_log(lambda e: e.get("report") == "SleepOver" and e["conn"] >= 3, "the hold report after the wake")
    assert len(inhibitors()) == 1, inhibitors()
