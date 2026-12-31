#!/usr/bin/env python3
"""Build an offline, relocatable Apple Silicon AISLE Studio disk image."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import urllib.request
import xml.etree.ElementTree as ET

if __package__:
    from .check_runtime import PUBLIC_PANELS, STUDIO_HELPERS, check_panels
else:
    from check_runtime import PUBLIC_PANELS, STUDIO_HELPERS, check_panels

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
AISLE_REV = "dbd34a71b6f82a011541b433306ca7e6a705e823"
FFMPEG_SHA = "6136812ea6d4e68bdba27e33c2a94382711cdf4f8602ffef056ff792bd6f9818"
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]


def run(*args, **kw):
    subprocess.run([str(x) for x in args], check=True, **kw)


def output(*args):
    return subprocess.check_output([str(x) for x in args], text=True).strip()


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def snapshot(repo, revision, target, *paths):
    target.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryFile() as archive:
        run("git", "-C", repo, "archive", revision, *paths, stdout=archive)
        archive.seek(0)
        with tarfile.open(fileobj=archive) as files:
            files.extractall(target, filter="data")


STUDIO_INPUTS = (
    "data", "robots", "skills/aisle-nexus-task", "tools/dora_skill_factory", "tools/mujoco_sim_server",
    "tools/nexus_workflow", "tools/g1",
    "eval_panels/panel_lock_receipt.json",
    *(f"eval_panels/{panel}.json" for panel in PUBLIC_PANELS),
)
G1_MESH_BASE = "https://raw.githubusercontent.com/unitreerobotics/unitree_ros/master/robots/g1_description/meshes/"


def prepare_meshes(studio, cache):
    """Fill only missing G1 meshes, checking cached and downloaded bytes alike."""
    pins = json.loads((HERE / "g1-meshes.json").read_text())
    for urdf in (studio / "data").glob("*/*.urdf"):
        for ref in {item.attrib["filename"] for item in ET.parse(urdf).iter("mesh")}:
            path = urdf.parent / ref
            if not path.resolve().is_relative_to(studio.resolve()):
                raise ValueError(f"Mesh outside Studio tree: {ref}")
            if urdf.parent.name != "g1":
                if not path.is_file() or not path.stat().st_size:
                    raise ValueError(f"Missing mesh for {urdf.name}: {ref}")
                continue
            if ref not in pins:
                raise ValueError(f"Pin the new G1 mesh in g1-meshes.json: {ref}")
            path.parent.mkdir(parents=True, exist_ok=True)
            if not path.exists():
                source = cache / ref
                if not source.is_file():
                    source.parent.mkdir(parents=True, exist_ok=True)
                    with tempfile.TemporaryDirectory(dir=source.parent) as scratch:
                        tmp = Path(scratch) / source.name
                        urllib.request.urlretrieve(G1_MESH_BASE + source.name, tmp)
                        if sha(tmp) != pins[ref]:
                            raise ValueError(f"Unexpected downloaded G1 mesh: {ref}")
                        tmp.replace(source)
                if sha(source) != pins[ref]:
                    raise ValueError(f"Incorrect cached G1 mesh: {source}")
                shutil.copy2(source, path)
            if sha(path) != pins[ref]:
                raise ValueError(f"Incorrect packaged G1 mesh: {ref}")


def stage_studio(studio, cache, revision="HEAD"):
    snapshot(ROOT, revision, studio, *STUDIO_INPUTS)
    check_panels(studio)
    prepare_meshes(studio, cache)
    for name in (
        "tools/mujoco_sim_server/mujoco_sim_server.py",
        "tools/mujoco_sim_server/bimanual_tshirt_fold_runner.py",
        "tools/dora_skill_factory/scenarios/tidybot_10_bimanual_tshirt_fold.json",
        "tools/g1/observe.py",
        "skills/aisle-nexus-task/main",
        "skills/aisle-nexus-task/manifest.json",
        "tools/nexus_workflow/worker.py",
        "data/adora_nano/adora_nano.urdf",
        "data/g1/g1.urdf",
        "data/so101/so101_new_calib.urdf",
        "data/so101/cube-to-plate.json",
    ):
        if not (studio / name).is_file():
            raise ValueError(f"Missing Studio release input: {name}")
    return studio


def stage_helpers(dest, release, dora):
    sources = [*(release / name for name in STUDIO_HELPERS), dora]
    for source in sources:
        if not source.is_file() or not os.access(source, os.X_OK):
            raise ValueError(f"Missing executable helper: {source}")
    dest.mkdir(parents=True, exist_ok=True)
    binaries = []
    for source in sources:
        path = dest / ("dora" if source == dora else source.name)
        shutil.copy2(source, path)
        binaries.append(path)
    return binaries


def ffmpeg(build):
    archive = build / "ffmpeg-8.0.3.tar.xz"
    if not archive.is_file() or sha(archive) != FFMPEG_SHA:
        urllib.request.urlretrieve(
            "https://ffmpeg.org/releases/ffmpeg-8.0.3.tar.xz", archive
        )
    if sha(archive) != FFMPEG_SHA:
        raise ValueError("Incorrect FFmpeg source archive")
    prefix = build / "ffmpeg"
    if not (prefix / "bin/ffmpeg").exists():
        with tarfile.open(archive) as files:
            files.extractall(build, filter="data")
        run("sh", HERE / "build_ffmpeg.sh", prefix, cwd=build / "ffmpeg-8.0.3")
    return prefix, archive


def copy_media(exe, res, libs, prefix, extra_bins=()):
    """Follow each FFmpeg load command, rewriting it relative to its consumer."""
    tools = res / "runtime/bin"
    tools.mkdir(parents=True, exist_ok=True)
    pending = [exe, *extra_bins]
    for name in ("ffmpeg", "ffprobe"):
        pending.append(Path(shutil.copy2(prefix / "bin" / name, tools / name)))
    while pending:
        item = pending.pop()
        flags = []
        for line in output("otool", "-L", item).splitlines()[1:]:
            dep = line.strip().split(" (compatibility")[0]
            if dep.startswith(("/System/Library/", "/usr/lib/", "@")):
                continue
            src = Path(dep)
            if src.parent.resolve() != (prefix / "lib").resolve():
                raise ValueError(
                    f"Unexpected external native dependency {item.name}: {dep}"
                )
            dest = libs / src.name
            if dest == item:
                flags.extend(["-id", "@rpath/" + item.name])
                continue
            if not dest.exists():
                shutil.copy2(src, dest)
                dest.chmod(0o755)
                pending.append(dest)
            flags.extend(
                ["-change", dep, "@loader_path/" + os.path.relpath(dest, item.parent)]
            )
        if flags:
            run("install_name_tool", *flags, item)


def python_runtime(res, aisle):
    # uv's managed interpreter is relocatable. A venv points back to its builder.
    interpreter = Path(
        output("uv", "python", "find", "--python-preference", "only-managed", "3.13.5")
    )
    base = Path(output(interpreter, "-c", "import sys; print(sys.base_prefix)"))
    dest = res / "runtime/python"
    ignore = shutil.ignore_patterns(
        "__pycache__", "*.pyc", "site-packages", ".DS_Store"
    )
    shutil.copytree(base / "lib", dest / "lib", ignore=ignore, symlinks=True)
    (dest / "bin").mkdir()
    shutil.copy2(interpreter.resolve(), dest / "bin/python3.13")
    (dest / "bin/python3").symlink_to("python3.13")
    site = dest / "lib/python3.13/site-packages"
    run(
        "uv",
        "pip",
        "install",
        "--python",
        dest / "bin/python3",
        "--target",
        site,
        "--only-binary",
        ":all:",
        "--require-hashes",
        "--link-mode",
        "copy",
        "-r",
        HERE / "requirements.lock",
    )
    # The pinned source tree contains the harness configuration and the simulator assets.
    (site / "aisle").symlink_to(
        os.path.relpath(aisle / "src/aisle", site), target_is_directory=True
    )
    # Install AISLE distribution metadata from its upstream wheel.
    with tempfile.TemporaryDirectory() as tmp:
        run("uv", "build", "--wheel", "--out-dir", tmp, aisle)
        import zipfile

        with zipfile.ZipFile(next(Path(tmp).glob("aisle-*.whl"))) as wheel:
            for name in wheel.namelist():
                if ".dist-info/" in name:
                    wheel.extract(name, site)
    # These generated console scripts have staging-path shebangs. Studio uses modules.
    if (site / "bin").exists():
        shutil.rmtree(site / "bin")
    harness = res / "runtime/bin/harness"
    harness.write_text(
        '#!/bin/sh\nexec "$(dirname "$0")/../python/bin/python3" -B -s -m aisle.harness.cli "$@"\n'
    )
    harness.chmod(0o755)


def resources(res, meta):
    notices = res / "ThirdPartyNotices"
    notices.mkdir()
    inventory = []
    for p in meta["packages"]:
        name = p["name"].replace("-", "_")
        crate = Path(p["manifest_path"]).parent
        if (crate / "resources").is_dir() and (
            name.startswith("makepad") or crate.is_relative_to(ROOT)
        ):
            shutil.copytree(
                crate / "resources",
                res / "makepad" / name / "resources",
                dirs_exist_ok=True,
                ignore=shutil.ignore_patterns(".DS_Store"),
            )
        inventory.append(
            {k: p.get(k) for k in ("name", "version", "source", "license")}
        )
        for f in list(crate.glob("LICENSE*")) + list(crate.glob("COPYING*")):
            if f.is_file():
                folder = notices / "rust" / (p["name"] + "-" + p["version"])
                folder.mkdir(parents=True, exist_ok=True)
                shutil.copy2(f, folder / f.name)
    (notices / "rust-packages.json").write_text(json.dumps(inventory, indent=2))
    for theme in ("ios", "ios_dark"):
        for phase in ("theme", "roles", "widgets"):
            (res / "makepad" / f"desktop_style_{theme}_{phase}").symlink_to(
                "makepad_widgets"
            )


def native_files(app):
    magic = {bytes.fromhex(s) for s in ("cffaedfe", "feedfacf", "cafebabe", "cafebabf")}
    for f in app.rglob("*"):
        if f.is_symlink():
            if not f.resolve(strict=True).is_relative_to(app):
                raise ValueError(f"External bundle symlink: {f}")
        elif f.is_file():
            with f.open("rb") as stream:
                if stream.read(4) in magic:
                    yield f


def normalize_library_id(binary):
    """Replace build paths without renaming already relocatable libraries."""
    lines = output("otool", "-arch", "arm64", "-D", binary).splitlines()
    if len(lines) != 2 or not lines[1].strip():
        raise ValueError(f"Missing or ambiguous install name for {binary}")
    # MuJoCo's plugins use the full @rpath/mujoco.framework/... identity
    # to find the library that the Python module has already loaded.
    if lines[1].strip().startswith(("@rpath/", "@loader_path/", "@executable_path/")):
        return
    run(
        "install_name_tool",
        "-id",
        "@rpath/" + binary.name,
        binary,
        stderr=subprocess.DEVNULL,
    )


def build_app(args, media, archive, repo, image, inputs):
    app = image / "AISLE Studio.app"
    contents = app / "Contents"
    res = contents / "Resources"
    exe = contents / "MacOS/aisle-studio"
    libs = contents / "Frameworks"
    for directory in (res, exe.parent, libs):
        directory.mkdir(parents=True, exist_ok=True)
    target = args.cargo_target_dir.resolve() if args.cargo_target_dir else args.build / "target"
    env = os.environ | dict(
        CARGO_TARGET_DIR=str(target),
        MAKEPAD_PACKAGE_DIR="../Resources/makepad",
        MACOSX_DEPLOYMENT_TARGET="14.0",
        PKG_CONFIG_PATH=str(media / "lib/pkgconfig"),
    )
    if args.cargo_target_dir is None:
        env["RUSTFLAGS"] = "-C link-arg=-Wl,-headerpad_max_install_names"
    run(
        "cargo",
        "build",
        "--locked",
        "--release",
        "-p",
        "aisle-studio",
        cwd=ROOT,
        env=env,
    )
    run(
        "cargo",
        "build",
        "--locked",
        "--release",
        "-p",
        "dorobot-nexus-native",
        "--bin",
        "nano_sim_server",
        cwd=ROOT,
        env=env,
    )
    run(
        "cargo",
        "build",
        "--locked",
        "--release",
        "-p",
        "dorobot-dora-factory",
        "--bins",
        cwd=ROOT,
        env=env,
    )
    shutil.copy2(target / "release/aisle-studio", exe)
    run("strip", "-x", exe)
    runtime_bin = res / "runtime/bin"
    extra_bins = stage_helpers(runtime_bin, target / "release", args.dora_bin)
    for helper in extra_bins:
        run("strip", "-x", helper)
    copy_media(exe, res, libs, media, extra_bins=extra_bins)
    inputs.rename(res / "studio")
    aisle = res / "AISLE"
    snapshot(repo, AISLE_REV, aisle)
    (aisle / "REVISION").write_text(AISLE_REV + "\n")
    python_runtime(res, aisle)
    run(res / "runtime/python/bin/python3", "-B", "-I", "-c", "import mujoco, numpy")
    meta = json.loads(
        output(
            "cargo",
            "metadata",
            "--locked",
            "--manifest-path",
            ROOT / "Cargo.toml",
            "--filter-platform",
            "aarch64-apple-darwin",
            "--format-version",
            "1",
        )
    )
    resources(res, meta)
    notices = res / "ThirdPartyNotices"
    shutil.copy2(archive, notices)
    shutil.copy2(HERE / "build_ffmpeg.sh", notices)
    shutil.copy2(HERE / "requirements.lock", notices)
    # Elevate the minimum if any wheel or library was built for a newer macOS.
    minimum = (14, 0)
    binaries = list(native_files(app))
    # Standalone CPython and repaired wheels can retain a build-time LC_ID_DYLIB.
    # Their consumers already load these private libraries through relative paths.
    for binary in binaries:
        if binary.suffix == ".dylib":
            normalize_library_id(binary)
    for start in range(0, len(binaries), 80):
        batch = binaries[start : start + 80]
        info = output("otool", "-arch", "arm64", "-l", *batch)
        for ver in re.findall(r"^\s*minos ([\d.]+)", info, re.M):
            minimum = max(minimum, tuple(int(v) for v in ver.split(".")[:2]))
        for dep in re.findall(r"^\s*name (/[^\n]+?) \(offset ", info, re.M):
            if not dep.startswith(("/usr/lib/", "/System/Library/")):
                raise ValueError(f"External install name: {dep}")
    minos = ".".join(map(str, minimum))
    (res / "release.json").write_text(
        json.dumps(
            dict(
                version=VERSION,
                studio_revision=output("git", "-C", ROOT, "rev-parse", "HEAD"),
                aisle_revision=AISLE_REV,
                nexus="0.4.0-native-rust",
                python="3.13.5",
                ffmpeg="8.0.3",
                minimum_macos=minos,
                architecture="arm64",
            ),
            indent=2,
        )
        + "\n"
    )
    with (contents / "Info.plist").open("wb") as out:
        plistlib.dump(
            dict(
                CFBundleName="AISLE Studio",
                CFBundleIdentifier="org.dorobot.aisle-studio",
                CFBundleExecutable=exe.name,
                CFBundlePackageType="APPL",
                CFBundleShortVersionString=VERSION.split("-")[0],
                CFBundleVersion=VERSION.split(".")[-1],
                LSMinimumSystemVersion=minos,
                NSHighResolutionCapable=True,
                NSCameraUsageDescription="Access a robot camera selected for calibration.",
            ),
            out,
        )
    for f in binaries:
        run("codesign", "--force", "--sign", "-", f, stderr=subprocess.DEVNULL)
    run("codesign", "--force", "--sign", "-", app)
    run(sys.executable, "-B", HERE / "check_runtime.py", app)
    run("codesign", "--verify", "--deep", "--strict", app)
    (image / "Applications").symlink_to("/Applications", target_is_directory=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument(
        "--aisle",
        type=Path,
        help="Existing checkout containing the pinned AISLE revision",
    )
    p.add_argument("--build", type=Path, required=True, help="Reusable build cache")
    p.add_argument("--mesh-cache", type=Path, default=ROOT / "data/g1",
                   help="G1 directory containing meshes/ (missing files are fetched)")
    p.add_argument("--dora-bin", type=Path, default=os.environ.get("DOROBOT_DORA_BIN") or shutil.which("dora"),
                   help="Dora CLI to bundle, defaults to DOROBOT_DORA_BIN or dora on PATH")
    p.add_argument("--check-inputs", action="store_true",
                   help="Validate the actual git archive and robot meshes without building")
    p.add_argument(
        "--cargo-target-dir",
        type=Path,
        help="Optional warm Cargo target directory to reuse (defaults to <build>/target)",
    )
    p.add_argument(
        "--out", type=Path, help="Directory for the finished DMG"
    )
    args = p.parse_args()
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        p.error("An Apple Silicon build Mac is required")
    args.build = args.build.resolve()
    args.build.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.build) as staging:
        inputs = stage_studio(Path(staging) / "studio", args.mesh_cache)
        if args.check_inputs:
            print("Studio runtime sources and robot meshes verified")
            return
        if not args.out:
            p.error("--out is required for a DMG build")
        if not args.dora_bin or not os.access(args.dora_bin, os.X_OK) or not args.dora_bin.is_file():
            p.error("Supply the Dora CLI with --dora-bin or DOROBOT_DORA_BIN")
        build_release(args, inputs)


def build_release(args, inputs):
    args.out.mkdir(parents=True, exist_ok=True)
    repo = args.aisle or args.build / "aisle-repo"
    if args.aisle is None and not repo.exists():
        run(
            "git",
            "clone",
            "--filter=blob:none",
            "https://github.com/moxin-org/AISLE.git",
            repo,
        )
    run("git", "-C", repo, "cat-file", "-e", AISLE_REV + "^{commit}")
    run("uv", "python", "install", "3.13.5")
    media, archive = ffmpeg(args.build)
    target = args.out.resolve() / f"AISLE-Studio-{VERSION}-macOS-arm64.dmg"
    with tempfile.TemporaryDirectory(dir=args.build) as tmp:
        image = Path(tmp) / "image"
        build_app(args, media, archive, repo, image, inputs)
        dmg = Path(tmp) / target.name
        run(
            "hdiutil",
            "create",
            "-volname",
            "AISLE Studio",
            "-srcfolder",
            image,
            "-fs",
            "HFS+",
            "-format",
            "UDZO",
            dmg,
        )
        run("hdiutil", "verify", dmg)
        shutil.copy2(dmg, target)
    target.with_suffix(".dmg.sha256").write_text(f"{sha(target)}  {target.name}\n")
    print(target)


if __name__ == "__main__":
    main()
