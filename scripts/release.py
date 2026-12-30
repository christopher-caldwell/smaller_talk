"""Prepare or publish a Smaller Talk macOS release from the repository root."""
import argparse
import fcntl
import gzip
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import resource
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import tomllib

from memory_bench import OFFLINE_SUITE

REPO = "christopher-caldwell/smaller_talk"
TARGET = Path("target")
HELPER = TARGET / "release/smaller-talk-speech-helper"


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def version_tuple(version):
    require(re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", version),
            "Expected a version like 0.9.5 without a v prefix.")
    return tuple(map(int, version.split(".")))


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def clean_tree():
    require(not output("git", "status", "--porcelain"), "Use a clean release checkout.")
    return output("git", "rev-parse", "HEAD^{tree}")


def smoke(image, version, folder):
    mount = folder / "mount"
    mount.mkdir()
    app = folder / "Smaller Talk.app"
    run("hdiutil", "verify", image)
    run("hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mount, image)
    try:
        run("ditto", mount / app.name, app)
    finally:
        run("hdiutil", "detach", mount)
    binary = app / "Contents/MacOS/Smaller Talk"
    run("lipo", binary, "-verify_arch", "arm64")
    run("codesign", "--verify", "--strict", app)
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    for key in ("CFBundleVersion", "CFBundleShortVersionString"):
        require(info[key] == version, f"Unexpected {key} in DMG.")
    data = folder / "profile"
    data.mkdir()
    env = dict(os.environ, SMALLER_TALK_DATA_DIR=str(data))
    for action in ("db-create", "db-migrate"):
        run(binary, action, env=env)
    with subprocess.Popen([binary], env=env) as app_process:
        try:
            time.sleep(5)
            require(app_process.poll() is None and (data / "chats.sqlite3").is_file(),
                    "Isolated app launch failed.")
        finally:
            if app_process.poll() is None:
                app_process.terminate()
                try:
                    app_process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    app_process.kill()
    return binary


class Release:
    def __init__(self, version, *, skip_benchmark=False):
        self.skip_benchmark = skip_benchmark
        version_tuple(version)
        self.version = version
        self.tag = "v" + version
        self.image = TARGET / f"Smaller-Talk-{version}-macos-arm64.dmg"
        self.speech = TARGET / f"Smaller-Talk-Speech-{version}-macos-arm64.gz"
        self.assets = (self.image, self.image.with_suffix(".dmg.minisig"),
                       self.speech, self.speech.with_suffix(".minisig"))
        self.record = TARGET / f"release-{version}.json"

    def prepared(self, tree):
        if not all(p.is_file() for p in (self.record, self.image, HELPER)):
            return False
        record = json.loads(self.record.read_text())
        benchmark = record.pop("benchmark", {})
        if benchmark == {"skipped": True}:
            return self.skip_benchmark and record == self.fingerprints(tree)
        suite = Path(benchmark.get("suite", ""))
        return (record == self.fingerprints(tree) and suite.is_file()
                and digest(suite) == benchmark.get("sha256"))

    def fingerprints(self, tree):
        return dict(tree=tree, dmg=digest(self.image), helper=digest(HELPER))

    def benchmark(self, binary):
        directory = Path(".dev/memory-bench") / f"release-{self.version}-{time.time_ns()}"
        run("just", "benchmark", "--binary", binary, "--output", directory,
            "--label", f"Smaller Talk {self.version} DMG")
        return self.verify_benchmark(binary, directory / "suite.json")

    @staticmethod
    def verify_benchmark(binary, suite):
        summary = json.loads(suite.read_text())
        playback = summary.get("groups", {}).get("playback/candidate", {})
        idle = playback.get("metrics", {}).get("idle.app_footprint_median_mib", {}).get("individual_runs", [])
        expected = {f"{kind}/candidate": 3 if kind == "playback" else 1 for kind in OFFLINE_SUITE}
        completed = {name: group["completed"] for name, group in summary["groups"].items()}
        require(summary["offline"] and summary["outcome"] == "completed"
                and completed == expected and summary["expected_attempts"] == sum(expected.values())
                and summary["binaries"]["candidate"]["sha256"] == digest(binary)
                and len(idle) == 3
                and all(isinstance(value, (int, float)) for value in idle),
                f"Missing or mismatched memory measurements in {suite}.")
        return {"suite": str(suite), "sha256": digest(suite)}

    def build(self, tree):
        require(shutil.disk_usage(TARGET).free >= 40_000_000_000,
                "Allow 15 GB for the local build and leave 25 GB free.")
        soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
        if soft < 8192:
            resource.setrlimit(resource.RLIMIT_NOFILE, (min(8192, hard), hard))
        os.environ.setdefault("RUST_TEST_THREADS", "4")
        for recipe in ("lint", "test", "dmg"):
            run("just", recipe)
        with tempfile.TemporaryDirectory() as folder:
            binary = smoke(self.image, self.version, Path(folder))
            benchmark = {"skipped": True} if self.skip_benchmark else self.benchmark(binary)
        require(clean_tree() == tree, "Source changed during the build.")
        record = dict(self.fingerprints(tree), benchmark=benchmark)
        self.record.write_text(json.dumps(record) + "\n")

    def sign(self):
        key = Path.home() / ".config/smaller-talk/release.key"
        with tempfile.TemporaryDirectory() as folder:
            if not key.is_file():
                print("Approve the Smaller Talk release signing key in 1Password.", flush=True)
                key = Path(folder) / "release.key"
                args = ["op", "document", "get", "Smaller Talk release signing key",
                        "--account", os.getenv("OP_ACCOUNT", "my.1password.com")]
                if os.getenv("OP_VAULT"):
                    args.extend(["--vault", os.environ["OP_VAULT"]])
                run(*args, "--out-file", key, stdout=subprocess.DEVNULL)
            run("bash", "scripts/sign_release.sh", self.version, key)

    def verify(self, folder, public_key):
        image, image_sig, speech, speech_sig = (folder / p.name for p in self.assets)
        with tempfile.TemporaryDirectory() as temp:
            helper = Path(temp) / "helper"
            with gzip.open(speech) as src, helper.open("wb") as dst:
                shutil.copyfileobj(src, dst)
            if folder == TARGET:
                require(digest(helper) == digest(HELPER), "Signed speech helper differs from build.")
            for path, sig, kind in ((image, image_sig, "version"), (helper, speech_sig, "speech")):
                run("minisign", "-V", "-P", public_key, "-m", path, "-x", sig)
                require(sig.read_text().splitlines()[2] == f"trusted comment: {kind}:{self.version}",
                        f"Wrong signed version for {path.name}.")

    def state(self):
        releases = json.loads(output("gh", "release", "list", "-R", REPO, "--limit", "100",
                                     "--json", "tagName,isDraft,isPrerelease"))
        matches = [r for r in releases if r["tagName"] == self.tag]
        require(len(matches) <= 1 and not any(r["isPrerelease"] for r in matches),
                "Conflicting release found.")
        if matches and not matches[0]["isDraft"]:
            return "public"
        return "draft" if matches else "new"

    def tags(self, commit):
        ref = "refs/tags/" + self.tag
        local = output("git", "tag", "--list", self.tag)
        if local:
            require(output("git", "rev-parse", ref + "^{commit}") == commit, "Local tag conflict.")
        refs = output("git", "ls-remote", "--tags", "origin", ref, ref + "^{}")
        remote = {name: sha for sha, name in (line.split() for line in refs.splitlines())}
        if remote:
            require(remote.get(ref + "^{}", remote.get(ref)) == commit, "Remote tag conflict.")
        return bool(local), bool(remote)

    def resume(self):
        args = (self.tag, "-R", REPO)
        expected = {p.name: p for p in self.assets}
        for attempt in range(2):
            draft = json.loads(output("gh", "release", "view", *args, "--json", "isDraft,assets"))
            present = {a["name"] for a in draft["assets"]}
            require(draft["isDraft"] and present <= expected.keys(), "Unexpected draft state.")
            if present:
                with tempfile.TemporaryDirectory() as folder:
                    run("gh", "release", "download", *args, "-D", folder)
                    for name in present:
                        require(digest(Path(folder) / name) == digest(expected[name]),
                                f"Draft asset conflict for {name}.")
            missing = expected.keys() - present
            if not missing:
                run("gh", "release", "edit", *args, "--draft=false", "--latest")
                return
            require(attempt == 0, "Draft upload incomplete.")
            run("gh", "release", "upload", *args, *(expected[name] for name in missing))

    def preflight(self, commit):
        require(output("gh", "api", f"repos/{REPO}", "--jq", ".permissions.push") == "true",
                "GitHub write access required.")
        require(output("gh", "api", f"repos/{REPO}/commits/main", "--jq", ".sha") == commit,
                "Check out the exact merged main commit before publishing.")
        latest = output("gh", "api", f"repos/{REPO}/releases/latest", "--jq", ".tag_name")
        require(version_tuple(latest.removeprefix("v")) < version_tuple(self.version),
                f"Refusing to replace latest release {latest}.")
        runs = json.loads(output("gh", "run", "list", "-R", REPO, "--workflow", "release.yml",
                                 "--branch", self.tag, "--json", "status"))
        require(all(r["status"] == "completed" for r in runs), "Release workflow already active.")

    def publish(self, tree):
        origin = output("git", "remote", "get-url", "--push", "origin")
        require(origin in (f"git@github.com:{REPO}.git", f"https://github.com/{REPO}.git",
                           f"https://github.com/{REPO}"), "Unexpected origin.")
        commit = output("git", "rev-parse", "HEAD")
        state = self.state()
        _, remote = self.tags(commit)
        if state == "public":
            require(remote, "Public tag missing.")
            self.public_check(commit)
            return
        self.preflight(commit)
        signed = all(p.is_file() for p in self.assets)
        ready = self.prepared(tree)
        if state == "draft" or signed:
            require(ready and signed, "Restore the original tested and signed files before resuming.")
        if ready and self.skip_benchmark:
            print("Reusing checked release files.", flush=True)
        elif ready:
            suite = Path(json.loads(self.record.read_text())["benchmark"]["suite"])
            print(f"Reusing memory benchmark: {suite}", flush=True)
        else:
            self.build(tree)
        if not signed:
            # A build can take several minutes. Recheck before asking for the key.
            require(self.prepared(tree) and clean_tree() == tree and self.state() == state,
                    "Release inputs changed before signing.")
            self.sign()
        self.verify(TARGET, Path("release.pub").read_text().strip())
        require(clean_tree() == tree and output("git", "rev-parse", "HEAD") == commit
                and self.prepared(tree) and self.state() == state, "Release inputs changed.")
        self.preflight(commit)
        local, remote = self.tags(commit)
        if not remote:
            if not local:
                run("git", "tag", self.tag, commit)
            run("git", "push", "origin", f"refs/tags/{self.tag}")
        if state == "draft":
            self.resume()
        else:
            run("bash", "scripts/publish_release.sh", self.tag)
        self.public_check(commit)

    def public_check(self, commit):
        require(self.tags(commit)[1], "Missing remote tag.")
        key = output("git", "show", commit + ":release.pub")
        url = f"https://github.com/{REPO}/releases"
        with tempfile.TemporaryDirectory() as folder:
            for asset in self.assets:
                dest = Path(folder) / asset.name
                run("curl", "-fsSL", "--retry", "4", "--retry-all-errors",
                    f"{url}/download/{self.tag}/{asset.name}", "-o", dest)
                if asset.exists():
                    require(digest(dest) == digest(asset), f"Public asset conflict for {asset.name}.")
            self.verify(Path(folder), key)
        latest = output("gh", "api", f"repos/{REPO}/releases/latest", "--jq", ".tag_name")
        require(latest == self.tag, "Release is public but not latest. Recheck before proceeding.")
        tags = output("gh", "release", "list", "-R", REPO, "--exclude-drafts", "--exclude-pre-releases",
                      "--json", "tagName", "--jq", ".[].tagName").splitlines()
        previous = max((t[1:] for t in tags if t != self.tag), key=version_tuple)
        run("just", "deps")
        run("cargo", "run", "--locked", "-p", "smaller-talk-desktop",
            "--example", "check_release", "--", previous)
        print(f"Verified {commit} at {url}/tag/{self.tag}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--prepare", action="store_true")
    mode.add_argument("--skip-benchmark", action="store_true")
    parser.add_argument("version")
    args = parser.parse_args()
    release = Release(args.version, skip_benchmark=args.skip_benchmark)
    if args.skip_benchmark:
        print("Skipping the offline memory benchmark by explicit request.", flush=True)
    manifest = tomllib.loads(Path("Cargo.toml").read_text())
    require(manifest["workspace"]["package"]["version"] == args.version,
            "Update Cargo.toml and Cargo.lock in the release PR first.")
    require(Path(os.getenv("CARGO_TARGET_DIR", "target")).resolve() == TARGET.resolve(),
            "Use the default target directory for releases.")
    TARGET.mkdir(exist_ok=True)
    with (TARGET / ".release.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        tree = clean_tree()
        if args.prepare:
            require(not any(p.exists() for p in release.assets[1:]), "Preserving signed files.")
            release.build(tree)
        else:
            release.publish(tree)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    signal.signal(signal.SIGHUP, signal.default_int_handler)
    try:
        main()
    except (OSError, subprocess.CalledProcessError, KeyboardInterrupt) as error:
        sys.exit(f"Release stopped. {error or 'Interrupted'}")
