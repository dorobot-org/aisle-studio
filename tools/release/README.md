# Apple Silicon release candidate

The DMG contains a single relocatable AISLE Studio app. Its Python runtime, pinned AISLE source and harness, Nexus Metal wheel, robot models, shared media libraries and FFmpeg tools travel with the app. The bundled reference controller, simulation, episode export and replay work offline. Cloud authoring requires the selected provider's CLI, credentials and connectivity.

Build on Apple Silicon with Xcode command-line tools, Rust, uv, pkg-config, git, the Dora 1.1 CLI and Python 3.12 or later. Pass `--dora-bin` to select a specific Dora executable. The builder downloads FFmpeg and hash-checked Python wheels, fetches any missing G1 meshes and checks out the pinned AISLE revision. A local checkout containing that revision can be supplied with `--aisle /path/to/AISLE`. Build from a committed Studio revision.

```sh
python3 tools/release/build_macos.py --build /tmp/aisle-studio-rc1 --out dist
```

Run the release input check before a build. It uses the same Git archive and mesh checks as the DMG build. For an offline check, point `--mesh-cache` at a G1 directory containing a complete `meshes/` folder.

```sh
python3 tools/release/build_macos.py --build /tmp/aisle-studio-rc1 --check-inputs
```

The builder checks the signed app before creating the DMG. To repeat the check, mount the DMG, copy the app outside the checkout and run the command below against that copy. The check verifies the packaged development and stress panels against their lock, rejects a bundled sealed panel, checks executable permissions, and starts both ImageWAM helpers with `--help` to catch outdated versions. It then uses the bundled Python runtime to request eight camera images, check two judge replies one physics tick apart, and stop two replays on and between sampling boundaries.

```sh
python3 tools/release/check_runtime.py "/path/to/staged/AISLE Studio.app"
```

The [evaluation guide](../imagewam_eval/README.md) covers the two public panels and offline review. A policy endpoint is required only to collect learned rollouts. The Python checkpoint server and model weights are separate from the app.

Optional hardware workflows use separate SDKs. Set `DOROBOT_LEROBOT_PYTHON` to the interpreter with LeRobot for SO-101. G1 observation requires `DOROBOT_G1_DDS_PYTHON` with Unitree SDK2 and Cyclone DDS. The offline simulation file check needs neither.

The version, component pins, minimum OS and source revisions are recorded in `Contents/Resources/release.json`. Verify the disk image with its adjacent SHA-256 file. This local RC is ad-hoc signed and has no Apple notarization ticket.
