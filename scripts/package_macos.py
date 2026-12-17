"""Package the locked desktop build as an Apple Silicon disk image."""

import json
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import tempfile


NAME = "Smaller Talk"
ASSETS = Path("crates/desktop/assets")


def run(*args):
    subprocess.run(args, check=True)


def make_icon(work, resources):
    # Rasterize once at full resolution, then supply each Finder size and scale.
    png = work / "icon.png"
    icons = work / "SmallerTalk.iconset"
    icons.mkdir()
    run("sips", "-s", "format", "png", ASSETS / "SmallerTalk.svg", "--out", png)
    for size in (16, 32, 128, 256, 512):
        for scale, suffix in ((1, ""), (2, "@2x")):
            output = icons / f"icon_{size}x{size}{suffix}.png"
            run("sips", "-Z", str(size * scale), png, "--out", output)
    run("iconutil", "-c", "icns", icons, "-o", resources / "SmallerTalk.icns")


def package():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]
    ))
    target = Path(metadata["target_directory"])
    desktop = next(p for p in metadata["packages"] if p["name"] == "smaller-talk-desktop")
    version = desktop["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise SystemExit("Release versions must be MAJOR.MINOR.PATCH")
    binary = target / "release" / desktop["name"]
    run("lipo", binary, "-verify_arch", "arm64")
    output = target / f"Smaller-Talk-{version}-macos-arm64.dmg"
    with tempfile.TemporaryDirectory(dir=target) as temp:
        work = Path(temp)
        volume = work / "volume"
        app = volume / f"{NAME}.app"
        contents = app / "Contents"
        (contents / "MacOS").mkdir(parents=True)
        (contents / "Resources").mkdir()
        shutil.copyfile(binary, contents / "MacOS" / NAME)
        (contents / "MacOS" / NAME).chmod(0o755)
        info = {
            "CFBundleIdentifier": "com.christophercaldwell.smallertalk",
            "CFBundleName": NAME,
            "CFBundleDisplayName": NAME,
            "CFBundleExecutable": NAME,
            "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": version,
            "CFBundleVersion": version,
            "CFBundleIconFile": "SmallerTalk.icns",
            "NSHighResolutionCapable": True,
        }
        (contents / "Info.plist").write_bytes(plistlib.dumps(info))
        make_icon(work, contents / "Resources")
        licenses = contents / "Resources" / "Licenses"
        licenses.mkdir()
        shutil.copyfile("crates/desktop/LICENSE-GPUI-APACHE", licenses / "LICENSE-GPUI-APACHE")
        shutil.copyfile("crates/speech/NOTICE.md", licenses / "Read-Aloud.md")
        shutil.copyfile("crates/speech/LICENSE-utf8proc.md", licenses / "LICENSE-utf8proc.md")
        run("codesign", "--force", "--sign", "-", app)
        run("codesign", "--verify", "--strict", app)
        (volume / "Applications").symlink_to("/Applications")
        image = work / output.name
        run("hdiutil", "create", "-volname", NAME, "-srcfolder", volume,
            "-format", "UDZO", image)
        run("hdiutil", "verify", image)
        image.replace(output)
    print(output)


if __name__ == "__main__":
    package()
