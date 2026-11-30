"""Reference evidence for REQ-LOCK-002/003, not Skorupa policy parity."""

from datetime import timedelta

from PIL import Image

runtime = "/run/skorupa-swaylock-reference"
client = runtime + "/client"


def wait_marker(name: str) -> None:
    machine.wait_for_file(f"{client}/{name}", timeout=timedelta(seconds=12))


def frame(name: str, covered: bool, wrong: bool = False) -> None:
    for _ in range(20):
        machine.screenshot(name)
        with Image.open(machine.out_dir / (name + ".png")) as image:
            rgb = image.convert("RGB")
            if covered:
                if wrong:
                    # The fixture fixes the indicator radius, ring and font.
                    # Ignore only their bounded central area after rejection.
                    x, y = rgb.width // 2, rgb.height // 2
                    indicator = (x - 80, y - 80, x + 80, y + 80)
                    if (255, 0, 255) not in rgb.crop(indicator).getdata():
                        continue
                    rgb.paste((0, 0, 0), indicator)
                if rgb.getbbox() is None:
                    return
            elif (
                rgb.getpixel((rgb.width // 8, rgb.height // 8)) == (34, 68, 102)
                and rgb.getpixel((rgb.width // 2 - 110, rgb.height // 2 + 70)) == (102, 34, 68)
            ):
                return
    raise AssertionError(f"did not present the expected frame: {name}")


machine.start()
machine.wait_for_unit("ydotoold.service")
wait_marker("mapped")
machine.succeed("swaylock --version")
machine.succeed("swaylock-fixture prepare")

with subtest("ordinary client is displayed and has input before locking"):
    frame("unlocked-before", covered=False)
    machine.send_key("a")
    wait_marker("baseline")

with subtest("packaged swaylock presents the lock and blocks ordinary input"):
    machine.succeed(f"runuser -u alice -- env SWAYSOCK={client}/sway.sock swaymsg exec /etc/skorupa-swaylock-reference-launch")
    machine.wait_until_succeeds(f"test -s {client}/lock-ready")
    frame("covered", covered=True)
    # Unlike the fresh post-unlock key, x is never valid client input.
    machine.send_key("x")
    machine.send_key("esc")
    machine.fail(f"test -e {client}/restored || test -e {client}/stray")

with subtest("wrong password is rejected before a new attempt"):
    machine.succeed("swaylock-fixture wrong")
    frame("password-rejected", covered=True, wrong=True)
    machine.fail(f"test -e {client}/pam-success || test -e {client}/locker-exit || test -e {client}/restored || test -e {client}/stray")

with subtest("a fresh correct password restores the desktop and ordinary input"):
    machine.succeed("swaylock-fixture correct")
    wait_marker("pam-success")
    wait_marker("locker-exit")
    machine.succeed(f"test \"$(cat {client}/locker-exit)\" = 0")
    frame("unlocked-after", covered=False)
    machine.send_key("z")
    wait_marker("restored")
    machine.fail(f"test -e {client}/stray")
