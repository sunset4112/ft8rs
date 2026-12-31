#!/usr/bin/env python3
"""Prepare traceable CI versions and package only the binaries each OS ships."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile
import time


NUMBER = r"(?:0|[1-9][0-9]*)"
PRERELEASE = r"(?:0|[1-9][0-9]*|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*)"
SEMVER = re.compile(
    rf"{NUMBER}\.{NUMBER}\.{NUMBER}"
    rf"(?:-{PRERELEASE}(?:\.{PRERELEASE})*)?"
    r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?"
)


def build_metadata(env, platform, arch=None):
    if platform not in ("linux", "windows", "macos"):
        raise ValueError("only Linux, Windows, and macOS packages are supported")
    if arch is None:
        arch = "arm64" if platform == "macos" else "x86_64"
    if arch not in ("x86_64", "arm64"):
        raise ValueError(f"unsupported architecture: {arch}")
    sha = env["GITHUB_SHA"]
    run_id = env["GITHUB_RUN_ID"]
    run_number = env["GITHUB_RUN_NUMBER"]
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("expected the full source commit SHA")
    if not re.fullmatch(r"[1-9][0-9]*", run_id):
        raise ValueError("expected a positive Actions run ID")
    if not re.fullmatch(r"[1-9][0-9]*", run_number):
        raise ValueError("expected a positive workflow build number")
    # A manual dispatch always produces development artifacts, even if its ref
    # happens to be a tag. Only a tag push is an official release.
    release = env["GITHUB_EVENT_NAME"] == "push" and env["GITHUB_REF_TYPE"] == "tag"
    if release:
        tag = env["GITHUB_REF_NAME"]
        if not tag.startswith("v") or not SEMVER.fullmatch(tag[1:]):
            raise ValueError("release tags must be v-prefixed SemVer versions")
        version = tag[1:]
    else:
        version = f"0.0.0-dev.{run_number}.g{sha[:12]}"
    package_name = f"ft8rs-{platform}-{arch}"
    archive_stem = package_name if release else f"{package_name}-{version}"
    if platform == "windows":
        archive_ext = ".zip"
    elif platform == "macos":
        archive_ext = ".dmg"
    else:
        archive_ext = ".tar.gz"
    return {
        "version": version,
        "channel": "release" if release else "dev",
        "commit": sha,
        "ref": env["GITHUB_REF"],
        "repository": env["GITHUB_REPOSITORY"],
        "run_id": run_id,
        "run_number": run_number,
        "run_url": (
            f"{env.get('GITHUB_SERVER_URL', 'https://github.com')}/"
            f"{env['GITHUB_REPOSITORY']}/actions/runs/{run_id}"
        ),
        "platform": platform,
        "arch": arch,
        "package_name": package_name,
        "archive_name": archive_stem + archive_ext,
    }


def readme_text(info):
    """Daily-use instructions for the binaries included on this platform."""
    platform = info["platform"]
    arch = info.get("arch", "x86_64")
    windows = platform == "windows"
    macos = platform == "macos"
    cli = r".\ft8rs-cli.exe" if windows else "./ft8rs-cli"
    if windows:
        start = (
            "WINDOWS QUICK START\n"
            "1. Extract the entire ZIP into a folder. Keep ALLCALL7.TXT beside\n"
            "   ft8rs.exe and ft8rs-cli.exe.\n"
            "2. Double-click ft8rs.exe.\n"
            "3. In Settings > Audio, select the receiver input and the channel\n"
            "   carrying the signal. Route receiver audio to this input.\n"
            "4. Choose a decode profile, then press Play to start monitoring.\n"
            "   Press Stop to stop capture. Results follow UTC 15-second slots.\n"
            "5. Allow microphone access for desktop applications in Windows\n"
            "   privacy settings if capture is unavailable.\n"
            "Use Settings > General > Language to select the UI language.\n"
        )
        runtime_req = (
            "These x86-64 builds require an x86-64-v3-capable CPU. This build uses\n"
            "RustFFT and has no FFTW runtime dependency.\n\n"
        )
    elif macos:
        start = (
            "MACOS QUICK START\n"
            "1. Open the DMG and drag ft8rs.app into Applications. For CLI use,\n"
            "   copy ft8rs-cli and ALLCALL7.TXT together into a local folder.\n"
            "2. Because the app is unsigned, right-click ft8rs.app and choose Open\n"
            "   on first launch (or clear quarantine with xattr -dr com.apple.quarantine /Applications/ft8rs.app).\n"
            "3. Allow microphone access for ft8.rs in System Settings > Privacy & Security.\n"
            "4. In Settings > Audio, select your receiver input and press Play.\n"
        )
        cpu_note = "Apple Silicon (arm64)" if arch == "arm64" else "Intel (x86_64)"
        runtime_req = (
            f"This macOS {cpu_note} build requires macOS 10.15 or newer. It uses\n"
            "RustFFT and has no FFTW runtime dependency.\n\n"
        )
    else:
        start = (
            "LINUX QUICK START\n"
            "1. Extract the entire archive, then open a terminal in its folder.\n"
            "   Keep ALLCALL7.TXT beside ft8rs-cli.\n"
            "2. Run ./ft8rs-cli monitor to list audio input devices.\n"
            "3. Choose a device and route receiver audio to that input, then run\n"
            "   ./ft8rs-cli monitor --device 0 --profile wsjtx\n"
            "   Replace 0 with the device index shown on your system.\n"
            "4. Press Ctrl+C to stop monitoring.\n"
            "This archive contains the CLI. It requires the system ALSA runtime\n"
            "libraries and permission to access your audio input.\n"
        )
        runtime_req = (
            "These x86-64 builds require an x86-64-v3-capable CPU. This build uses\n"
            "RustFFT and has no FFTW runtime dependency.\n\n"
        )
    return (
        f"ft8.rs {info['version']} ({info['channel']})\n\n"
        "A receive-only FT8 audio monitor.\n\n"
        + start
        + "\nCOMMAND-LINE USE\n"
        "Open a terminal in the extracted folder. Examples:\n\n"
        f"  {cli} monitor\n"
        f"  {cli} monitor --device 0 --profile wsjtx\n"
        f"  {cli} file recording.wav --start-time 261103_120000\n"
        f"  {cli} --help\n\n"
        "PROFILES AND DATABASE\n"
        "Start with WSJT-X for ordinary listening. JTDX and Hybrid offer other\n"
        "receive paths. DX requires a target callsign. Keep ALLCALL7.TXT next\n"
        "to the executables for JTDX, Hybrid and DX callsign lookup.\n\n"
        "IF NO MESSAGES APPEAR\n"
        "Check the selected input and channel, receiver audio routing and\n"
        "input level. Ensure the signal is FT8 and synchronize the system\n"
        "clock. Allow a slot to finish before judging the first results.\n\n"
        "RUNTIME REQUIREMENTS\n"
        + runtime_req
        + "HELP AND LICENSE\n"
        f"User guide: https://github.com/{info['repository']}/blob/{info['commit']}/docs/USAGE.md\n"
        f"Run {cli} license for copyright and license notices.\n\n"
        "BUILD DETAILS\n"
        f"Source: {info['commit']}\nRef: {info['ref']}\nBuild: {info['run_url']}\n"
        "See BUILD-INFO.json for the full build record.\n"
    )


def create_dmg(staging, archive, volume_name):
    """Build a compressed UDZO macOS disk image via hdiutil (with retry for transient busy errors)."""
    if archive.exists():
        archive.unlink()
    cmd = [
        "hdiutil",
        "create",
        "-volname",
        volume_name,
        "-srcfolder",
        str(staging),
        "-ov",
        "-format",
        "UDZO",
        "-imagekey",
        "zlib-level=9",
        str(archive),
    ]
    last_err = ""
    for attempt in range(1, 4):
        proc = subprocess.run(cmd, capture_output=True, text=True)
        if proc.returncode == 0 and archive.is_file():
            return
        last_err = (proc.stderr or proc.stdout or f"exit={proc.returncode}").strip()
        if attempt < 3:
            time.sleep(2.0 * attempt)
    raise RuntimeError(f"hdiutil create failed after 3 attempts: {last_err}")


def package(root, info, output, bin_dir=None, app_bundle=None, dmg_builder=None):
    output.mkdir(parents=True, exist_ok=True)
    platform = info["platform"]
    windows = platform == "windows"
    macos = platform == "macos"
    src_bin_dir = Path(bin_dir) if bin_dir is not None else (root / "target/release")
    if windows:
        binaries = ["ft8rs.exe", "ft8rs-cli.exe"]
    elif macos:
        binaries = ["ft8rs-cli"] if app_bundle is not None else ["ft8rs", "ft8rs-cli"]
    else:
        binaries = ["ft8rs-cli"]

    with tempfile.TemporaryDirectory(prefix="ft8rs-package-", dir=output) as work:
        staging = Path(work) / info["package_name"]
        staging.mkdir()
        for binary in binaries:
            destination = staging / binary
            shutil.copy2(src_bin_dir / binary, destination)
            if not windows:
                destination.chmod(destination.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
        if macos and app_bundle is not None:
            bundle_dest = staging / "ft8rs.app"
            shutil.copytree(Path(app_bundle), bundle_dest, symlinks=True)
            app_exe = bundle_dest / "Contents/MacOS/ft8rs"
            if app_exe.is_file():
                app_exe.chmod(app_exe.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
            apps_link = staging / "Applications"
            if not apps_link.exists() and not apps_link.is_symlink():
                os.symlink("/Applications", apps_link)
        shutil.copy2(root / "crates/ft8rs-core/ALLCALL7.TXT", staging / "ALLCALL7.TXT")
        (staging / "BUILD-INFO.json").write_text(json.dumps(info, indent=2) + "\n", encoding="utf-8")
        (staging / "README.txt").write_text(
            readme_text(info),
            encoding="utf-8",
        )
        archive = output / info["archive_name"]
        if macos:
            builder = dmg_builder or create_dmg
            builder(staging, archive, f"ft8.rs {info['version']}")
        else:
            suffix = ".zip" if windows else ".tar.gz"
            shutil.make_archive(
                str(archive)[:-len(suffix)], "zip" if windows else "gztar",
                root_dir=work, base_dir=info["package_name"],
            )
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    Path(str(archive) + ".sha256").write_text(f"{digest}  {archive.name}\n", encoding="utf-8")
    return archive


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    metadata = commands.add_parser("metadata")
    metadata.add_argument("--platform", choices=("linux", "windows", "macos"), required=True)
    metadata.add_argument("--arch", choices=("x86_64", "arm64"), default=None)
    metadata.add_argument("--output", type=Path, required=True)
    archive = commands.add_parser("package")
    archive.add_argument("--metadata", type=Path, required=True)
    archive.add_argument("--root", type=Path, default=Path.cwd())
    archive.add_argument("--output-dir", type=Path, default=Path("dist"))
    archive.add_argument("--bin-dir", type=Path, default=None)
    archive.add_argument("--app-bundle", type=Path, default=None)
    args = parser.parse_args()
    if args.command == "metadata":
        info = build_metadata(os.environ, args.platform, arch=args.arch)
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(info, indent=2) + "\n", encoding="utf-8")
        if os.environ.get("GITHUB_OUTPUT"):
            with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as outputs:
                outputs.write(f"release_tag=v{info['version']}\n")
                outputs.write(f"artifact_name={info['package_name']}-{info['version']}\n")
                outputs.write(f"archive_name={info['archive_name']}\n")
                # Build metadata may contain '-' without being a prerelease.
                prerelease = "-" in info["version"].split("+", 1)[0]
                outputs.write(f"prerelease={str(prerelease).lower()}\n")
        if os.environ.get("GITHUB_STEP_SUMMARY"):
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
                summary.write(f"### {info['package_name']}\n\nVersion: `{info['version']}`\n\n")
                summary.write(f"Source commit: `{info['commit']}`\n\n[Build record]({info['run_url']})\n")
        print(info["version"])
    else:
        info = json.loads(args.metadata.read_text(encoding="utf-8"))
        print(package(args.root, info, args.output_dir, bin_dir=args.bin_dir, app_bundle=args.app_bundle))


if __name__ == "__main__":
    main()
