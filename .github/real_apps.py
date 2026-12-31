"""purgd remove and purgd clean with the real tools of the system and pkexec. It removes apps, so it
only runs on a computer or in a container that GitHub throws away afterwards."""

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

AT_SCREEN = "at-screen"
is_at_screen = sys.argv[1:] == [AT_SCREEN]
if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or (os.getuid() != 0 and not is_at_screen):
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
        if os.getuid() == 0:
            person = pwd.getpwnam(USER)
            os.initgroups(USER, person.pw_gid)
            os.setgid(person.pw_gid)
            os.setuid(person.pw_uid)
        os.chdir(HOME)
        os.execve("/usr/local/bin/purgd", ["purgd", *words.split()], ENV)
    fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("4H", 40, 120, 0, 0))
    steps, raw, text, start = list(steps), b"", "", 0
    end = time.monotonic() + 240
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


def clean(items, count, *steps):
    """Ticks these in the list. None of them is ticked at the start."""
    ticks = [("q leaves", " ")] + [("c cleans", "\x1b[B "), ] * (count - 1)
    done = f"c cleans {count} item"
    question = r"can't be undone[\s\S]*Cancel"
    return purgd(f"clean -s {items}", *ticks, (done, "c"), (question, "\r"), *steps)


def is_installed(package):
    words = ["dpkg-query", "-W", "-f=${db:Status-Status}", package]
    return subprocess.run(words, capture_output=True, text=True).stdout == "installed"


def add_flatpak(name, option, user=None, runtime="org.example.None/x86_64/1"):
    app = f"org.example.{name}"
    build = Path("/tmp/build", name)
    menu = build / "export/share/applications"
    menu.mkdir(parents=True)
    (build / "files").mkdir()
    (build / "files/data").write_text("x" * 5000)
    (build / "metadata").write_text(
        f"[Application]\nname={app}\nruntime={runtime}\ncommand=data\n"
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
    code, _, left = purgd("remove zathura", (r"zathura-cb[\s\S]*keep its data\?[\s\S]*Cancel", "\r"))
    gone = {"galculator", "zathura", "zathura-cb"}
    check("exactly what was shown went", code == 0 and not left and installed() == before - gone)
    check("its settings stayed", settings.is_dir())


def test_package_files(item, folder, end, stays=lambda path: False):
    """Of what a tool downloaded, all goes that `stays` doesn't keep."""
    before = {path for path in folder.rglob(f"*{end}")}
    keeps = {path for path in before if stays(path)}
    check("there are package files", before > keeps)
    code, _, _ = purgd(f"clean {item} --yes")
    check("--yes takes no package files", code != 0 and set(folder.rglob(f"*{end}")) == before)
    code, _, left = clean(item, 1, *([(PASSWORD_ASKED, PASSWORD + "\n")] if USER != "root" else []))
    check("exactly these went", code == 0 and not left and set(folder.rglob(f"*{end}")) == keeps)


def test_log():
    """Finished files of 128 MB each, with the names that journald gives."""
    run("journalctl", "--rotate")
    folder = next(path for path in Path("/var/log/journal").iterdir() if path.is_dir())
    real = next(folder.glob("system@*.journal"))
    start, _, _ = real.name.removesuffix(".journal").rsplit("-", 2)
    numbers = [(0x10000000 + i, 0x7000000000000 + i) for i in range(8)]
    made = [folder / f"{start}-{number:016x}-{time:016x}.journal" for number, time in numbers]
    for path in made:
        shutil.copy2(real, path)
        run("fallocate", "--length", "128M", str(path))
    code, _, left = clean("system-log", 1, (PASSWORD_ASKED, PASSWORD + "\n"))
    is_there = [path.exists() for path in made]
    check("the oldest of the log went, the newest stayed", not is_there[0] and is_there[-1])
    size = sum(path.stat().st_blocks * 512 for path in folder.iterdir())
    check("the log has at most 500 MB", code == 0 and not left and size <= 500 * 1024 * 1024)
    check("the file in use stayed", (folder / "system.journal").exists())


def test_crash_reports():
    folder = Path("/var/crash")
    folder.mkdir(exist_ok=True)
    folder.chmod(0o1777)
    reports = [folder / f"_usr_bin_{name}.crash" for name in ["a.0", "b.1000"]]
    for path in reports:
        path.write_bytes(os.urandom(2_000_000))
    kept = [folder / "notes.txt", folder / "with space.crash", folder / "inside" / "c.crash"]
    kept[2].parent.mkdir()
    for path in kept:
        path.write_text("stays")
    link, target = folder / "link.crash", Path("/etc/purgd-test")
    target.write_text("stays")
    link.symlink_to(target)
    code, _, left = clean("crash-reports", 1, (PASSWORD_ASKED, "wrong-password\n"))
    check("a wrong password deletes nothing", code != 0 and not left and all(path.exists() for path in reports))
    code, _, left = clean("crash-reports", 1, (PASSWORD_ASKED, PASSWORD + "\n"))
    check("the reports went", code == 0 and not left and not any(path.exists() for path in reports))
    check("nothing else went", all(path.exists() for path in [*kept, target]) and link.is_symlink())


def test_old_kernel():
    """The two oldest that Ubuntu still has. The running one is newer."""
    words = ["apt-cache", "search", "--names-only", r"^linux-image-[0-9.]+-[0-9]+-generic$"]
    lines = subprocess.run(words, capture_output=True, text=True, check=True).stdout.split("\n")
    numbers = lambda version: [int(number) for number in re.findall(r"\d+", version)]
    versions = [line.split()[0].removeprefix("linux-image-") for line in lines if line]
    old, next_one = sorted(versions, key=numbers)[:2]
    for version in [old, next_one]:
        run("apt-get", "install", "-y", "--no-install-recommends", f"linux-image-{version}")
    code, text, left = clean("old-kernel", 1, (PASSWORD_ASKED, PASSWORD + "\n"))
    parts = [f"linux-{part}-{old}" for part in ["image", "modules"]]
    check("the old kernel went", code == 0 and not left and not any(map(is_installed, parts)))
    check("its files too", not Path(f"/boot/vmlinuz-{old}").exists())
    running = os.uname().release
    stays = all(Path(f"/boot/vmlinuz-{version}").exists() for version in [next_one, running])
    check("the running one and the newest two stayed", stays and is_installed(f"linux-image-{next_one}"))
    menu = Path("/boot/grub/grub.cfg").read_text()
    check("the boot menu fits", old not in menu and running in menu)
    run("dpkg", "--audit")


def add_runtime(name, option, user=None):
    build = Path("/tmp/build", f"runtime-{name}{option}")
    (build / "usr").mkdir(parents=True)
    (build / "files").mkdir()
    (build / "usr/data").write_bytes(os.urandom(3_000_000))
    (build / "metadata").write_text(
        f"[Runtime]\nname=org.example.{name}\nruntime=org.example.{name}/x86_64/1\n"
        f"sdk=org.example.{name}/x86_64/1\n"
    )
    repo = f"/tmp/repo-runtime-{name}{option}"
    run("flatpak", "build-export", "--runtime", repo, str(build), "1")
    remote = f"runtime-{name}"
    run("flatpak", "remote-add", option, "--no-gpg-verify", remote, repo, user=user)
    run("flatpak", "install", option, "-y", "--runtime", remote, f"org.example.{name}//1", user=user)
    # Flatpak keeps what people install themselves.
    run("flatpak", "pin", option, "--remove", f"runtime/org.example.{name}/x86_64/1", user=user)


def test_app_by_hand():
    """As install scripts do it, with a service and a link."""
    share, units = Path("/usr/local/share/applications"), Path("/usr/local/lib/systemd/user")
    folder, link = Path("/usr/local/lib/byhand"), Path("/usr/local/bin/byhand")
    for path in [share, units, folder / "bin"]:
        path.mkdir(parents=True, exist_ok=True)
    shutil.copy("/bin/true", folder / "bin/byhand")
    link.symlink_to(folder / "bin/byhand")
    entry, unit = share / "byhand.desktop", units / "byhand.service"
    entry.write_text("[Desktop Entry]\nType=Application\nName=Byhand\nExec=byhand %u\n")
    unit.write_text(f"[Service]\nExecStart={link} server\n")
    data, beside = HOME / ".config/byhand", Path("/usr/local/lib/byhand-2")
    run("mkdir", "-p", str(data), user=USER)
    beside.mkdir()
    parts = [folder, link, entry, unit]
    folder.chmod(0o777)
    code, text, _ = purgd("remove byhand --yes")
    check("what others can change stays", code != 0 and "Not only the system" in text)
    # GitHub lets everyone write in some of these, unlike a usual system.
    for path in {folder, *(above for part in parts for above in part.parents)}:
        path.chmod(0o755)
    code, _, left = purgd("remove byhand --yes", (PASSWORD_ASKED, "wrong-password\n"))
    check("a wrong password leaves the app", code != 0 and not left and all(os.path.lexists(path) for path in parts))
    code, _, left = purgd("remove byhand --yes", (PASSWORD_ASKED, PASSWORD + "\n"))
    check("all of the app went", code == 0 and not left and not any(os.path.lexists(p) for p in parts))
    check("its data and what is beside it stayed", data.is_dir() and beside.is_dir())


def test_runtimes():
    """`Shared` is unused in the home, but an app for all users needs it from the system."""
    add_runtime("Unused", "--system")
    add_runtime("Shared", "--system")
    add_runtime("Shared", "--user", USER)
    add_flatpak("Needs", "--system", runtime="org.example.Shared/x86_64/1")
    system, own = Path("/var/lib/flatpak/runtime"), HOME / ".local/share/flatpak/runtime"
    code, _, _ = clean(f"{system} {own}", 2, (PASSWORD_ASKED, PASSWORD + "\n"))
    check("both unused ones went", code == 0 and not (system / "org.example.Unused").exists())
    check("also from the home", not (own / "org.example.Shared").exists())
    check("what an app needs stayed", (system / "org.example.Shared").exists())


def test_old_snaps():
    """As somebody who sits at the computer, whom polkit then only asks once."""
    run("snap", "set", "system", "refresh.retain=5")
    # From the store, as purgd can't compare the versions of snaps that are made here.
    for way, track in [("install", "1.24"), ("refresh", "1.28"), ("refresh", "1.30")]:
        run("snap", way, "--classic", f"--channel={track}/stable", "kubectl")
        run("su", "-", USER, "-c", "/snap/bin/kubectl version --client")
    snaps, data = Path("/var/lib/snapd/snaps"), HOME / "snap/kubectl"
    check("there are old versions", len(list(snaps.glob("kubectl_*"))) == 3)
    current = os.readlink("/snap/kubectl/current")
    (data / current / "mine").write_text("my work")
    output = Path("/tmp/at-screen.txt")
    unit = ["User=" + USER, "PAMName=login", "TTYPath=/dev/tty8", "StandardInput=tty-force"]
    unit += [f"StandardOutput=file:{output}", f"StandardError=file:{output}"]
    session = {"XDG_SEAT": "seat0", "XDG_VTNR": "8", "XDG_SESSION_TYPE": "tty"}
    session["RUNNER_ENVIRONMENT"] = "github-hosted"
    shutil.copy(__file__, "/tmp/real_apps.py")
    options = [word for one in unit for word in ("-p", one)]
    options += [f"--setenv={name}={value}" for name, value in session.items()]
    run("chvt", "8")
    words = ["systemd-run", "--wait", "--collect", *options, "/usr/bin/python3", "/tmp/real_apps.py"]
    ended = subprocess.run([*words, AT_SCREEN], timeout=300)
    print(output.read_text(errors="replace"), flush=True)
    check("it worked at the screen", ended.returncode == 0)
    after = [path.stem for path in snaps.glob("kubectl_*")]
    check("only the one in use stayed", after == [f"kubectl_{current}"])
    check("and its data", (data / current / "mine").exists())


if is_at_screen:
    current = f"kubectl_{os.readlink('/snap/kubectl/current')}"
    snaps = Path("/var/lib/snapd/snaps").glob("kubectl_*.snap")
    old = " ".join(str(path) for path in snaps if path.stem != current)
    code, text, left = clean(old, 2, (PASSWORD_ASKED, PASSWORD + "\n"))
    check("both old versions went", code == 0 and not left)
    check("with one password", len(re.findall(r"Password: ", text)) == 1)
    sys.exit()

shutil.copy(sys.argv[1], "/usr/local/bin/purgd")
if shutil.which("pacman"):
    test_packages(
        ["pacman", "-S", "--noconfirm"],
        ["pacman", "-Qq"],
        Path("/etc/pacman.conf"),
        lambda text: text.replace("[options]", "[options]\nHoldPkg = galculator"),
    )
    listed = subprocess.run(["pacman", "-Q"], capture_output=True, text=True).stdout.split("\n")
    installed = tuple("-".join(line.split()) + "-" for line in listed if line)
    cache = Path("/var/cache/pacman/pkg")
    test_package_files("pacman-package-files", cache, ".zst", lambda path: path.name.startswith(installed))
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
    run("dnf5", "install", "-y", "--setopt=keepcache=True", "galculator")
    test_package_files("dnf-package-files", Path("/var/cache/libdnf5"), ".rpm")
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
    (r"keep its data\?[\s\S]*Cancel", "\r"),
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
        (r"Its data goes too,[\s\S]*can't be restored[\s\S]*Cancel", "\r"),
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

test_app_by_hand()
test_runtimes()

test_old_snaps()
run("apt-get", "install", "-y", "--download-only", "galculator")
test_package_files("apt-package-files", Path("/var/cache/apt/archives"), ".deb")
test_log()
test_crash_reports()
test_old_kernel()
