"""REQ-LAYOUT-003/006 and REQ-INPUT-002 on a real guest seat and KMS output."""

from datetime import timedelta

from PIL import Image

machine.start()
machine.wait_for_unit("user@1000.service")
runtime_dir = "/run/user/1000"
user = f"runuser -u alice -- env XDG_RUNTIME_DIR={runtime_dir}"
wayland = f"{user} WAYLAND_DISPLAY=wayland-1"
machine.wait_for_file(f"{runtime_dir}/wayland-1")
machine.succeed(f"{wayland} wayland-info")


def start_client(number: int) -> None:
    name = f"client-{number}"
    machine.succeed(
        f"{user} systemd-run --user --unit={name} -E WAYLAND_DISPLAY=wayland-1 "
        f"skorupa-vm-client {number} {runtime_dir}/{name}.input {runtime_dir}/{name}.mapped"
    )
    machine.wait_for_file(f"{runtime_dir}/{name}.mapped", timeout=timedelta(seconds=10))


def verify_screen(name: str, color: tuple[int, int, int]) -> None:
    pixel = None
    for _ in range(12):
        machine.screenshot(name)
        with Image.open(machine.out_dir / (name + ".png")) as image:
            pixel = image.convert("RGB").getpixel((image.width // 4, image.height // 2))
        if pixel == color:
            return
        machine.succeed("sleep 0.25")
    raise AssertionError(f"{name}: expected {color} at the sample point, saw {pixel}")


start_client(1)
verify_screen("first-workspace", (197, 42, 55))
# REQ-PERF-015: the virtual KMS connector supplies no hardware provenance.
machine.wait_until_succeeds(f"test -s {runtime_dir}/client-1.feedback", timeout=timedelta(seconds=10))
flags = int(machine.succeed(f"cat {runtime_dir}/client-1.feedback"))
assert flags & 0x7 == 0, f"unexpected vsync, hw_clock or hw_completion flags: {flags:#x}"
start_client(2)
verify_screen("first-remains-visible", (197, 42, 55))

machine.send_key("meta_l-2")
verify_screen("second-workspace", (41, 63, 188))
machine.send_key("a")
machine.wait_until_succeeds(f"grep -q a {runtime_dir}/client-2.input", timeout=timedelta(seconds=10))
assert machine.succeed(f"cat {runtime_dir}/client-2.input") == "a"
machine.send_key("meta_l-1")
verify_screen("returned-to-first", (197, 42, 55))
# Observing B proves client 1 has processed any earlier A on its Wayland connection.
machine.send_key("b")
machine.wait_until_succeeds(f"grep -q b {runtime_dir}/client-1.input", timeout=timedelta(seconds=10))
assert machine.succeed(f"cat {runtime_dir}/client-1.input") == "b"
