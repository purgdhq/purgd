"""purgd remove with the real package tools and pkexec. It removes apps, so it only runs on a
computer or in a container that GitHub throws away afterwards."""

import fcntl
import os
import pty
import pwd
import re
import select
import shutil
import struct
import subprocess
import sys
import termios
import time
from pathlib import Path

if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or os.getuid() != 0:
    sys.exit("This removes apps. It only runs as root on a runner of GitHub.")

IS_UBUNTU = shutil.which("apt-get")
# In a container there is only root, who needs no password.
USER, HOME = ("tester", Path("/home/tester")) if IS_UBUNTU else ("root", Path("/root"))
PASSWORD = "right-password"
ENV = {"HOME": str(HOME), "USER": USER, "PATH": "/usr/bin:/bin", "TERM": "xterm", "LANG": "C.UTF-8"}
PASSWORD_ASKED = r"Password: $"


def run(*words, user=None):
    options = {"user": user, "group": user, "extra_groups": [], "env": ENV, "cwd": HOME}
    subprocess.run(words, check=True, **(options if user else {}))


def purgd(words, *steps):
    """Runs it as the user in a terminal. Each step is what to wait for, and what to type then."""
    child, terminal = pty.fork()
    if child == 0:
        person = pwd.getpwnam(USER)
        os.initgroups(USER, person.pw_gid)
        os.setgid(person.pw_gid)
        os.setuid(person.pw_uid)
        os.chdir(HOME)
        os.execve("/usr/local/bin/purgd", ["purgd", *words.split()], ENV)
    fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("4H", 40, 120, 0, 0))
    steps, raw, text, start = list(steps), b"", "", 0
    end = time.monotonic() + 120
    # Several people can be allowed to answer.
    who = re.compile(r"(\d+)\.[^\n]*\b" + USER + r"\b.*Choose identity[^:]*: $", re.S)
    while True:
        if not select.select([terminal], [], [], max(0, end - time.monotonic()))[0]:
            sys.exit(f"{words}: too slow, waits for {steps[:1]}:\n{text}")
        try:
            raw += os.read(terminal, 4096)
        except OSError:
            break
        text = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]|\r", "", raw.decode(errors="replace"))
        if asked := who.search(text, start):
            os.write(terminal, asked[1].encode() + b"\n")
            start = len(text)
        elif steps and re.search(steps[0][0], text[start:]):
            os.write(terminal, steps.pop(0)[1].encode())
            start = len(text)
    code = os.waitstatus_to_exitcode(os.waitpid(child, 0)[1])
    print(f"--- purgd {words}: {code}\n{text}", flush=True)
    return code, text, steps


def check(what, is_true):
    print("ok" if is_true else "FAILED", what, flush=True)
    if not is_true:
        sys.exit(1)


def is_installed(package):
    words = ["dpkg-query", "-W", "-f=${db:Status-Status}", package]
    return subprocess.run(words, capture_output=True, text=True).stdout == "installed"


def add_flatpak(name, option, user=None):
    app = f"org.example.{name}"
    build = Path("/tmp/build", name)
    menu = build / "export/share/applications"
    menu.mkdir(parents=True)
    (build / "files").mkdir()
    (build / "files/data").write_text("x" * 5000)
    (build / "metadata").write_text(
        f"[Application]\nname={app}\nruntime=org.example.None/x86_64/1\ncommand=data\n"
    )
    entry = f"[Desktop Entry]\nType=Application\nName={name}\nExec=data\n"
    (menu / f"{app}.desktop").write_text(entry)
    run("flatpak", "build-export", f"/tmp/repo-{name}", str(build), "stable")
    remote = [f"local-{name}", f"/tmp/repo-{name}"]
    run("flatpak", "remote-add", option, "--no-gpg-verify", *remote, user=user)
    run("flatpak", "install", option, "-y", "--no-deps", remote[0], app, user=user)
    data = HOME / ".var/app" / app / "data"
    run("mkdir", "-p", str(data), user=USER)
    return data


def add_snap():
    """Made here, as few small snaps in the store are in the menu. Returns a file of the user."""
    build = Path("/tmp/build/snap")
    (build / "meta/gui").mkdir(parents=True)
    (build / "bin").mkdir()
    (build / "bin/demo").write_text("#!/bin/sh\n")
    (build / "bin/demo").chmod(0o755)
    (build / "meta/snap.yaml").write_text(
        "name: purgd-demo\nversion: '1'\nsummary: Demo\ndescription: Demo\nbase: core24\n"
        "confinement: strict\ngrade: stable\napps:\n  purgd-demo:\n    command: bin/demo\n"
    )
    entry = "[Desktop Entry]\nType=Application\nName=Snapdemo\nExec=purgd-demo\n"
    (build / "meta/gui/purgd-demo.desktop").write_text(entry)
    run("snap", "pack", str(build), "/tmp/build", "--filename=demo.snap")
    run("snap", "install", "--dangerous", "/tmp/build/demo.snap")
    run("mkdir", "-p", str(HOME / "snap/purgd-demo/common"), user=USER)
    mine = HOME / "snap/purgd-demo/common/mine"
    run("sh", "-c", 'echo "my work" > "$0"', str(mine), user=USER)
    return mine


def test_packages(install, list_all, settings_of_tool, hold):
    """An app that nothing needs, and one that a plugin needs. `hold` lets the tool keep the first."""
    run(*install, "galculator", "zathura", "zathura-cb")

    def installed():
        return set(subprocess.run(list_all, capture_output=True, text=True).stdout.split())

    settings = HOME / ".config/zathura"
    settings.mkdir(parents=True)
    before = installed()
    usual = settings_of_tool.read_text() if settings_of_tool.exists() else ""
    settings_of_tool.write_text(hold(usual))
    code, text, _ = purgd("remove galculator --yes")
    check("what the tool holds stays", code != 0 and "can't be removed" in text)
    settings_of_tool.write_text(usual)
    code, text, _ = purgd("remove zathura --yes")
    check("--yes takes nothing else along", code != 0 and "zathura-cb" in text)
    check("nothing went", installed() == before)
    code, _, _ = purgd("remove galculator --yes")
    check("only the app went", code == 0 and installed() == before - {"galculator"})
    remove = ("c removes 1 item", "c"), (r"Remove Zathura[\s\S]*Cancel", "\x1b[D\r")
    code, _, left = purgd("remove zathura", *remove)
    gone = {"galculator", "zathura", "zathura-cb"}
    check("exactly what was shown went", code == 0 and not left and installed() == before - gone)
    check("its settings stayed", settings.is_dir())


shutil.copy(sys.argv[1], "/usr/local/bin/purgd")
if shutil.which("pacman"):
    test_packages(
        ["pacman", "-S", "--noconfirm"],
        ["pacman", "-Qq"],
        Path("/etc/pacman.conf"),
        lambda text: text.replace("[options]", "[options]\nHoldPkg = galculator"),
    )
    sys.exit()
if shutil.which("dnf5"):
    test_packages(
        ["dnf5", "install", "-y", "--setopt=install_weak_deps=False"],
        ["rpm", "-qa", "--qf", "%{NAME}\n"],
        Path("/etc/dnf/protected.d/galculator.conf"),
        lambda _: "galculator\n",
    )
    run("dnf5", "check")
    history = subprocess.run(["dnf5", "history", "list"], capture_output=True, text=True).stdout
    check("dnf's history has it", "dnf5 remove -y --no-autoremove" in history)
    sys.exit()

run("useradd", "--create-home", "--groups", "sudo", USER)
subprocess.run(["chpasswd"], input=f"{USER}:{PASSWORD}", text=True, check=True)
settings = HOME / ".config/vifm"
run("mkdir", "-p", str(settings), user=USER)

# Ubuntu's server image has a package without files of its own that needs htop.
if is_installed("ubuntu-server"):
    code, text, _ = purgd("remove htop --yes")
    check("what the system needs stays", code != 0 and is_installed("htop"))
    check("it says why", "ubuntu-server would go too" in text)

for answer in ["wrong-password\n", "\x03"]:
    code, text, left = purgd("remove vifm --yes", (PASSWORD_ASKED, answer))
    check(f"{answer!r} removes nothing", not left and code != 0 and is_installed("vifm"))
    check("it says that the app stayed", "Vifm stayed." in text)

code, text, left = purgd(
    "remove vifm",
    ("c removes 1 item", "c"),
    (r"Remove Vifm, .*\?", "\x1b[D\r"),
    (PASSWORD_ASKED, PASSWORD + "\n"),
)
check("the right password removes it", not left and code == 0 and not is_installed("vifm"))
check("its settings stayed", "Removed Vifm" in text and settings.is_dir())

everyone, own = add_flatpak("Everyone", "--system"), add_flatpak("Own", "--user", USER)
for name, data in [("Everyone", everyone), ("Own", own)]:
    # Flatpak only asks if the system's rules say so.
    code, _, _ = purgd(f"remove {name} --yes", (PASSWORD_ASKED, PASSWORD + "\n"))
    folders = [Path("/var/lib/flatpak"), HOME / ".local/share/flatpak"]
    is_gone = not any((folder / "app" / f"org.example.{name}").exists() for folder in folders)
    check(f"{name} is gone and its data stayed", code == 0 and is_gone and data.is_dir())

_, text, _ = purgd("remove", ("q leaves", "q"))
check("what they left is found", all(name in text for name in ["Everyone", "Own"]))

# What snapd does with the data can't be undone by purgd, so it is proven here.
mine = add_snap()
for keeps_copies in [True, False]:
    if not keeps_copies:
        run("snap", "set", "system", "snapshots.automatic.retention=no")
        run("snap", "install", "--dangerous", "/tmp/build/demo.snap")
    code, text, _ = purgd("remove snapdemo --yes")
    check("--yes never takes data along", code != 0 and mine.exists() and "Snapdemo stays" in text)
    code, text, left = purgd(
        "remove snapdemo",
        ("c removes 1 item", "c"),
        (r"Its data goes too,[\s\S]*can't be restored[\s\S]*Cancel", "\x1b[D\r"),
        (PASSWORD_ASKED, PASSWORD + "\n"),
    )
    is_gone = not list(Path("/var/lib/snapd/snaps").glob("purgd-demo_*"))
    check("the snap is gone", not left and code == 0 and is_gone)
    check("snapd deleted its data", not mine.exists())
    copy = re.search(r"sudo snap restore (\d+)", text)
    check("purgd only names a copy that is there", bool(copy) == keeps_copies)
    if copy:
        run("snap", "restore", copy[1])
        check("the copy brings the data back", mine.read_text() == "my work\n")
