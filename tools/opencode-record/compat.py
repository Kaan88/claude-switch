"""Check one official OpenCode release against native chat, entirely offscreen."""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
import zipfile
from pathlib import Path

from isolation import IsolatedRoot, system_env
from live import build_tests

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
CACHE = Path(os.getenv("LOCALAPPDATA") or Path.home() / ".cache") / "claude-switch-opencode-compat"
RELEASES = "https://api.github.com/repos/anomalyco/opencode/releases"
VERSION = r"[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?"
STABLE = r"v[0-9]+\.[0-9]+\.[0-9]+"
# Set only by the workflow, so shared runners stay under GitHub's API rate limit. Read once and taken out of the
# environment, so no child process sees it; sent only to api.github.com and never along a redirect.
GITHUB_TOKEN = os.environ.pop("OPENCODE_COMPAT_GITHUB_TOKEN", "")


def api(path):
    request = urllib.request.Request(RELEASES + path, headers={"Accept": "application/vnd.github+json"})
    if GITHUB_TOKEN:
        request.add_unredirected_header("Authorization", f"Bearer {GITHUB_TOKEN}")
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


def newest_stable():
    # The repository also publishes other packages (process-daemon-v*, cli-rs-v*), so releases/latest can name one.
    for release in api("?per_page=50"):
        if not release["draft"] and not release["prerelease"] and re.fullmatch(STABLE, release["tag_name"]):
            return release
    raise ValueError("No stable OpenCode release among the newest 50")


def cli_version(binary):
    root = IsolatedRoot.create("http://127.0.0.1:1")
    try:
        return subprocess.check_output(
            [binary, "--version"], cwd=root.workspace, env=root.build_env(), text=True, timeout=30
        ).strip().removeprefix("opencode v")
    finally:
        root.cleanup()


def download(want, run):
    if want == "installed":
        want = cli_version("opencode")
    if want != "latest" and not re.fullmatch(VERSION, want):
        raise ValueError("Expected latest, installed or a release number")
    release = newest_stable() if want == "latest" else api("/tags/v" + want)
    version = release["tag_name"].removeprefix("v")
    if not re.fullmatch(VERSION, version) or want not in ("latest", version):
        raise ValueError("Unexpected OpenCode release tag")
    arch = {"amd64": "x64", "x86_64": "x64", "arm64": "arm64", "aarch64": "arm64"}[platform.machine().lower()]
    system = platform.system().lower()
    suffix = "tar.gz" if system == "linux" else "zip"
    name = f"opencode-{system}-{arch}.{suffix}"
    asset = next((a for a in release["assets"] if a["name"] == name), None)
    if not asset:
        raise FileNotFoundError(f"No release asset for {name}")
    digest = asset.get("digest") or ""
    if not re.fullmatch("sha256:[0-9a-f]{64}", digest):
        raise ChecksumError(f"No published SHA-256 for {name}")
    archive = CACHE / version / name
    archive.parent.mkdir(parents=True, exist_ok=True)

    def verified(path):
        with path.open("rb") as f:
            return "sha256:" + hashlib.file_digest(f, "sha256").hexdigest() == digest

    if not archive.exists() or not verified(archive):
        print(f"Downloading {name} for {version}")
        with tempfile.TemporaryDirectory(dir=archive.parent) as tmp:
            part = Path(tmp) / name
            with urllib.request.urlopen(asset["browser_download_url"], timeout=120) as response, part.open("wb") as f:
                shutil.copyfileobj(response, f)
            if not verified(part):
                raise ChecksumError(f"SHA-256 mismatch for {name}")
            part.replace(archive)
    print(f"Verified {name} {digest}")
    os.utime(archive.parent)
    binary = run / ("opencode.exe" if os.name == "nt" else "opencode")
    with binary.open("xb") as dest:
        if suffix == "zip":
            with zipfile.ZipFile(archive) as z, z.open(binary.name) as src:
                shutil.copyfileobj(src, dest)
        else:
            with tarfile.open(archive) as tar, tar.extractfile(binary.name) as src:
                shutil.copyfileobj(src, dest)
    binary.chmod(0o700)
    if cli_version(binary) != version:
        raise ValueError("Downloaded executable reported another version")
    return version, binary


class ChecksumError(ValueError):
    pass


def check(args, run, out, report):
    try:
        version, binary = download(args.version, run)
    except FileNotFoundError:
        report("FAIL asset")
        raise
    except ChecksumError:
        report("FAIL checksum")
        raise
    except Exception:
        report("FAIL download")
        raise
    report(f"OpenCode {version} on {platform.system()}")
    selected = {s.strip() for s in args.only.split(",")} if args.only else {"live", "fixtures"}
    codes = {f"{n:02}" for n in range(1, 13)}
    if selected - codes - {"live", "fixtures"}:
        raise ValueError("Use live, fixtures or scenario numbers 01 through 12")
    failed = False
    complete = True
    try:
        exe = build_tests()
    except Exception:
        report("FAIL build")
        raise
    if "live" in selected:
        cmd = [sys.executable, "-B", "-u", HERE / "live.py", "--binary", binary]
        with subprocess.Popen(cmd, stdout=subprocess.PIPE, text=True, errors="replace") as proc:
            count = 0
            total = 0
            for line in proc.stdout:
                print(line, end="")
                if summary := re.match(r"running (\d+) tests?", line):
                    total = int(summary[1])
                match = re.search(r"test opencode_chat::live_tests::(live_\w+) \.\.\. (ok|FAILED)", line)
                if match:
                    count += 1
                    report(f"{'PASS' if match[2] == 'ok' else 'FAIL'} {match[1]}")
            complete = count == total and total > 0
            failed = proc.wait() != 0 or not complete
        report("FAIL live" if failed else "PASS live (live_20 skipped, optional plugin)")

    wanted = codes if "fixtures" in selected else selected & codes
    if wanted:
        cmd = [sys.executable, "-B", "-u", HERE / "record.py", "--binary", binary,
               "--out", run, "--label", version, "--only", ",".join(sorted(wanted))]
        recorded = subprocess.run(cmd).returncode == 0
        report("PASS recorder and leak check" if recorded else "FAIL recorder or leak check")
        failed |= not recorded
        complete &= recorded
        folder = run / version
        if recorded and (args.keep or args.out):
            target = out / f"recordings-{run.name}" / version
            shutil.copytree(folder, target)
            report(f"Recordings in {target}")
        for code in sorted(wanted):
            files = sorted(folder.glob(code + "*.jsonl"))
            if len(files) != (2 if code == "03" else 1):
                report(f"FAIL missing or unexpected recordings for {code}")
                failed = True
                complete = False
            for path in files:
                env = dict(system_env(), OPENCODE_RECORDINGS=str(folder), OPENCODE_RECORDING=path.name)
                result = subprocess.run([exe, "opencode_compat_recording", "--ignored"], env=env,
                                        stdout=subprocess.PIPE, text=True, errors="replace")
                ok = result.returncode == 0 and "1 passed" in result.stdout
                if not ok:
                    print(result.stdout)
                report(f"{'PASS' if ok else 'FAIL'} {path.stem}")
                failed |= not ok
    report("INCOMPLETE" if not complete else "MISMATCH" if failed else "PASS")
    return int(failed)


def prune_cache():
    # Only our version folders and completed mkdtemp runs. Never prune custom output.
    for parent, pattern, limit in ((CACHE, VERSION, 3), (CACHE / "runs", r"tmp[a-z0-9_]{8}", 5)):
        folders = [p for p in parent.iterdir() if re.fullmatch(pattern, p.name) and p.is_dir()
                   and p.resolve() == p.absolute() and not (p / ".running").exists()]
        for old in sorted(folders, key=lambda p: p.stat().st_mtime, reverse=True)[limit:]:
            shutil.rmtree(old)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", default="latest")
    parser.add_argument("--only", default="")
    parser.add_argument("--out", default="")
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()
    runs = CACHE / "runs"
    runs.mkdir(parents=True, exist_ok=True)
    out = Path(args.out).resolve() if args.out else Path(tempfile.mkdtemp(dir=runs))
    out.mkdir(parents=True, exist_ok=True)
    os.chdir(REPO)
    print(f"Report: {out / 'report.md'}")
    with (out / "report.md").open("w", encoding="utf-8") as f:
        def report(line):
            print(line)
            print("    " + line, file=f, flush=True)

        try:
            if not args.out:
                (out / ".running").touch()
            with tempfile.TemporaryDirectory(dir=CACHE) as scratch:
                return check(args, Path(scratch), out, report)
        except Exception as exc:
            report(f"ERROR {exc}")
            raise
        finally:
            if not args.out:
                (out / ".running").unlink(missing_ok=True)
            prune_cache()


if __name__ == "__main__":
    sys.exit(main())
