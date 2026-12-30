"""purgd remove with the real apt, Flatpak and pkexec. It adds a user and removes apps, so it only
runs on a computer that GitHub throws away afterwards."""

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

USER, PASSWORD = "tester", "right-password"
HOME = Path("/home", USER)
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


shutil.copy(sys.argv[1], "/usr/local/bin/purgd")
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
