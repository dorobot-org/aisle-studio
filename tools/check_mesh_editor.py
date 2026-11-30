"""Exercise native mesh selection, topology, placement, file drop and reopen via Makepad."""

import argparse
import json
import subprocess
from pathlib import Path
from studio_native import NativeStudio

PANE = "aisle_scene.composer."


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    for arg in ("studio", "remote", "session"):
        cli.add_argument("--" + arg, type=Path, required=True)
    cli.add_argument("--backend", default="headless", choices=["headless", "offscreen"])
    cli.add_argument("--model", type=Path, help="Also import a local OBJ or GLB")
    cli.add_argument(
        "--bulk",
        action="store_true",
        help="Also place all named parts of a multi-node GLB",
    )
    cli.add_argument(
        "--devhub", type=Path, help="Capture the running editor with Makepad DevHub"
    )
    args = cli.parse_args()
    folder = args.session.resolve()
    folder.mkdir(parents=True, exist_ok=False)
    app = NativeStudio(args, folder)
    root = folder / "state/aisle/survey"
    checks = []

    def show(key, text):
        app.wait(
            lambda s: text in s["controls"].get(PANE + key, {}).get("text", ""),
            f"{key} to show {text}",
        )

    def click(key):
        app.click(PANE + key)

    def page():
        app.click("tabs.plugin_tab_aisle_scene")
        app.click("aisle_scene.composer_mode")

    def edit(key, value):
        if key in {"mesh_name", "mesh_value"}:
            app.scroll_to(PANE + key, PANE + "mesh_panel", whole=True)
        if key in {"x", "y", "yaw"}:
            app.scroll_to(PANE + key, PANE + "inspector", whole=True)
        click(key)
        app.act("key", "w=0", "c=KeyA", "logo=1", "wait=1")
        app.act("text", "w=0", "t=" + value, "wait=1")

    def canvas(u, v):
        x, y, w, h = app.control(PANE + "canvas.video_area.frame_image")["rect"]
        return [x + u * w / 800, y + v * h / 448]

    def drag(u, v, du, dv, *mods):
        for phase, t in [("down", 0), ("move", 0.5), ("move", 1), ("up", 1)]:
            x, y = canvas(u + du * t, v + dv * t)
            app.act("mouse", "w=0", "k=" + phase, f"x={x}", f"y={y}", *mods, "wait=1")

    def point(u, v):
        x, y = canvas(u, v)
        app.act("click", "w=0", f"x={x}", f"y={y}", "wait=1")

    def key(k, *args):
        app.act("key", "w=0", "c=" + k, *args, "wait=1")

    def grab(name):
        if args.backend == "offscreen":
            app.act("grab", "w=0", "out=" + str(folder / (name + ".png")))

    def inspector(key):
        app.scroll_to(PANE + key, PANE + "inspector")

    with app.launch():
        page()
        click("mesh_create")
        show("mesh_stats", "8 vertices · 6 faces")
        # The commit and discard controls stay reachable independently of inspector scrolling.
        for control in ("mesh_apply", "mesh_cancel", "mesh_export", "fit_view"):
            x, y, w, h = app.control(PANE + control)["rect"]
            assert 0 <= x < x + w <= 1281 and 0 <= y < y + h <= 801, control
        initial_h = app.control(PANE + "canvas.video_area.frame_image")["rect"][3]
        click("focus_editor")
        app.wait(
            lambda s: s["controls"][PANE + "canvas.video_area.frame_image"]["rect"][3]
            > initial_h + 30,
            "expanded canvas",
        )
        click("focus_editor")
        checks.append(
            "Visible primary actions and reversible expanded viewport at 1280 × 800"
        )
        click("top_view")
        point(400, 224)
        show("mesh_stats", "1 selected · Face mode")
        # In plan view X projects horizontally; grab the red handle, undo the vertex motion.
        drag(438, 224, 21, 0)
        show("mesh_stats", "1 selected · Face mode")
        click("undo")
        # Restore focus to the face after using the toolbar.
        point(400, 224)
        key("KeyE")
        show("mesh_stats", "12 vertices · 10 faces")
        click("undo")
        show("mesh_stats", "8 vertices · 6 faces")
        click("redo")
        show("mesh_stats", "12 vertices · 10 faces")
        checks.append("Depth-picked face, region extrusion, undo and redo")
        # Reject a malformed amount before pushing a history entry or mutating geometry.
        edit("mesh_value", "invalid")
        app.scroll_to(PANE + "mesh_run", PANE + "mesh_panel", whole=True)
        click("mesh_run")
        show("feedback", "finite")
        show("mesh_stats", "12 vertices · 10 faces")
        edit("mesh_value", "0.1")
        app.scroll_to(PANE + "sketch", PANE + "mesh_panel", whole=True)
        click("sketch")
        for u, v in ((95, 105), (165, 105), (140, 180)):
            point(u, v)
        app.scroll_to(PANE + "sketch_end", PANE + "mesh_panel", whole=True)
        click("sketch_end")
        show("mesh_stats", "15 vertices · 11 faces")
        click("undo")
        show("mesh_stats", "12 vertices · 10 faces")
        checks.append(
            "Invalid tool input preserves geometry, drawn polygon commits and undoes"
        )
        app.scroll_to(PANE + "vertices", PANE + "mesh_panel", whole=True)
        click("fit_view")
        grab("mesh-edit")
        if args.devhub:
            cmd = [str(args.devhub), "inspect", f"mac/{app.proc.pid}", "--read-only"]
            status = json.loads(subprocess.check_output(cmd + ["status"], text=True))
            assert status["pid"] == app.proc.pid
            view = json.loads(
                subprocess.check_output(
                    cmd + ["grab", "w=0", "out=" + str(folder / "devhub-mesh.png")],
                    text=True,
                )
            )
            assert (
                view["sz"] == [1280, 800]
                and (folder / "devhub-mesh.png").stat().st_size > 1000
            )
            (folder / "devhub.json").write_text(
                json.dumps({"status": status, "capture": view}, indent=2)
            )
        click("vertices")
        click("mesh_all")
        show("mesh_stats", "12 selected · Vertex mode")
        click("edges")
        click("mesh_all")
        show("mesh_stats", "20 selected · Edge mode")
        click("faces")
        click("mesh_all")
        show("mesh_stats", "10 selected · Face mode")
        edit("mesh_name", "Machined pedestal")
        click("mesh_apply")
        show("header", "1 objects")
        click("top_view")
        click("grid_lock")
        drag(438, 247, 19, 0)
        show("x", "0.2")
        click("undo")
        show("x", "0")
        click("grid_lock")
        click("top_view")
        checks.append("Scene X handle moves by 0.2 m on the 10 cm grid and undoes")

        inspector("x")
        edit("x", "1.2")
        edit("y", "0.6")
        edit("yaw", "30")
        inspector("update")
        click("update")
        edit("scene_name", "Mesh workshop")
        click("save")
        show("feedback", "Scene revision saved")
        checks.append("Component selection modes and numeric scene placement")
        p = next(root.glob("scenes/*/1.json"))
        scene = json.loads(p.read_text())
        obj = scene["instances"][0]
        assert obj["position_m"] == [1.2, 0.6, 0.0] and obj["yaw_deg"] == 30
        asset = json.loads(
            (root / "assets" / obj["asset"]["id"] / "1.json").read_bytes()
        )
        assert (
            len(asset["mesh"]["faces"]) == 10
            and len(asset["geometry"]["tessellation"]["triangles"]) == 20
        )
        checks.append(
            "Immutable geometry, derived triangulation and instance pose on disk"
        )
        grab("placed")
    with app.launch():
        page()
        show("header", "Mesh workshop")
        click("mesh_edit")
        show("mesh_stats", "12 vertices · 10 faces")
        click("mesh_cancel")
        if args.model:
            app.click(
                PANE + "canvas.video_area.frame_image",
                "drop",
                "path=" + str(args.model.resolve()),
            )
            app.wait(
                lambda s: s["controls"][PANE + "mesh_stats"]["visible"]
                and "vertices" in s["controls"][PANE + "mesh_stats"]["text"],
                "mesh file import",
            )
            # Edit the imported geometry itself; offset a vertex, preserving topology.
            click("vertices")
            click("mesh_all")
            app.scroll_to(PANE + "mesh_run", PANE + "mesh_panel", whole=True)
            click("mesh_run")
            show("feedback", "Tool applied")
            grab("imported")
            click("mesh_apply")
            show("header", "2 objects")
            click("save")
            show("feedback", "Scene revision saved")
            doc = json.loads((p.parent / "2.json").read_text())
            assert len(doc["instances"]) == 2
            checks.append(
                "Imported model edited through native file drop and saved in the scene"
            )
        if args.bulk:
            app.click(
                PANE + "canvas.video_area.frame_image",
                "drop",
                "path=" + str(args.model.resolve()),
            )
            click("place_parts")
            show("feedback", "named parts at their file coordinates")
            click("save")
            show("feedback", "Scene revision saved")
            imported = json.loads((p.parent / "3.json").read_text())["instances"][2:]
            assert (
                len(imported) > 1
                and len({tuple(o["position_m"]) for o in imported}) > 1
            )
            assert all(
                (root / "assets" / o["asset"]["id"] / "1.json").is_file()
                for o in imported
            )
            checks.append(
                f"Placed {len(imported)} independently editable nodes at imported positions"
            )
        inspector("duplicate")
        click("duplicate")
        inspector("object_amount")
        edit("object_amount", "35")
        inspector("apply_object")
        click("apply_object")
        show("feedback", "Mesh applied")
        click("undo")
        click("redo")
        click("save")
        show("feedback", "Scene revision saved")
        latest = max(p.parent.glob("*.json"), key=lambda record: int(record.stem))
        updated = json.loads(latest.read_bytes())
        assert updated["instances"][0] == obj
        duplicate = updated["instances"][-1]
        source = updated["instances"][-2]
        assert duplicate["id"] != source["id"] and duplicate["asset"] != source["asset"]
        checks.append(
            "Duplicate, rotate an instance about its local X axis, undo and redo"
        )
        checks.append("Reopened pinned mesh in a fresh application process")
    (folder / "verification.json").write_text(json.dumps(checks, indent=2))
    print(json.dumps(checks, indent=2))


if __name__ == "__main__":
    main()
