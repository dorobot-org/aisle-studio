# Model and place assets in AISLE Studio

Open **Scene → Scene editor**. **New mesh** creates the selected cube, plane, cylinder or UV sphere. **Edit mesh** opens the selected scene instance. A measured box or table opens as editable polygons. **Expand editor** gives the viewport more space.

## Import a room

Drop an OBJ or binary glTF file on the viewport, or choose **Import**. Studio uses metres. OBJ uses Z up. GLB nodes use their glTF transforms and Y-up convention. A multi-node GLB opens a library of named parts. Select a part to work on it, or choose **Place all parts** to reconstruct the layout. Whole-room placement keeps the relative positions, assigns independent asset pins and expands the room footprint as needed.

Use **Section** and a height such as 1.5 m to look through a ceiling. The clipping plane affects picking and drawing in the scene view. **Full room** restores the entire view. In **Scene objects**, **Frame**, **Hide** and **Show all** help locate a part. **Edit mesh** isolates its geometry.

## Edit the geometry

Click a visible component to select it. Shift-click extends or toggles the selection. Keys **1**, **2** and **3** choose vertices, edges and faces. **A** selects all components of the current type. Drag a coloured axis handle to move a selection. For an exact transform, choose **Move**, **Rotate** or **Scale**, an axis and a value, then **Apply tool**. Rotation takes degrees, scale takes a factor and move takes metres. **Normal / uniform** uses the selection normal for direction or a uniform scale. **G**, **R** and **S** arm a drag transform. **X**, **Y** and **Z** constrain it. Release to commit or press **Esc** to cancel.

| To do this | Select and apply |
| --- | --- |
| Extend a surface | Select one or more faces and use **Extrude region**. **E** repeats extrusion with the displayed axis and distance. |
| Add a border | Select faces and use **Inset faces** with a fraction between zero and one. |
| Add detail | **Subdivide** faces or edges. **Loop cut** follows the opposite edges around a quad strip from one selected edge. |
| Cut or remove an edge | **Split face** connects two non-neighbouring vertices on one face. **Dissolve edge** joins the two faces beside a shared edge. |
| Shape corners | **Bevel vertices** trims closed corners by a fraction below 0.5. |
| Close an opening | **Bridge edges** joins two open edges. **Fill boundary** closes a selected boundary loop. |
| Draw a new polygon | **Draw face**, choose a Z plane, then click corners in order. Clicking an existing visible vertex reuses it. **Finish face** closes the polygon. |
| Clean or style geometry | Merge selected vertices at their centre, delete components, duplicate faces, mirror across an axis, reverse normals or paint faces by hex colour. |

Alt-drag orbits, Shift-Alt-drag pans and the scroll wheel zooms. **Top view** gives a plan projection. **Frame** restores the fitted view. Use **Undo** and **Redo** to traverse the mesh history. Invalid operations leave the previous geometry available.

## Place and save

**Apply mesh to scene** saves an asset revision and pins the edited instance to it. Other instances keep their original pins. **Discard draft** returns to the scene. **Export** writes polygon OBJ or triangulated GLB with material colours. The GLB importer reads embedded triangle primitives and base or vertex colour. UV textures, rigging and procedural modifier stacks are separate workflows.

Move an object by dragging it on the floor or grabbing an X, Y or Z handle. **Grid 10 cm** quantizes dragging. For exact placement, enter X/Y/Z and yaw under **Scene objects**, then **Apply pose**. **Transform object** applies local-axis rotation or scale about the geometry centre. **Snap** aligns the object with the floor or a measured placement surface. Click **Save revision** to keep the layout and its asset pins for a task.

## Nexus behavior

Fixed geometry uses its authored triangles. Movable geometry uses a convex collision hull, its declared mass, and the authored mesh for camera rendering. Concave movable assemblies need separate bodies for internal gaps to participate in physics. The room compiler treats parts of a fixed imported assembly as architectural geometry. The built-in floor supplies contact at grade, including beneath an imported floor slab. The original triangles remain visible. Pose and placement checks use metric bounds and fixed triangle surfaces.

## Repeat the checks

Use the Makepad revision pinned by Studio and set the variables below to the local executable paths. Each native check expects a new output directory. The full room check needs the AISLE Python environment, Nexus and a GLB with named components around a clear robot start.

```sh
cargo test --locked -p dorobot-studio-core --lib
cargo build --locked -p aisle-studio
python3 tools/check_mesh_editor.py --studio "$STUDIO" --remote "$MAKEPAD_REMOTE" \
  --backend offscreen --session "$OUTPUT/editor" --model "$ROOM_GLB" --bulk
"$AISLE_PYTHON" tools/check_mesh_contacts.py
"$AISLE_PYTHON" tools/check_mesh_room.py --studio "$STUDIO" --remote "$MAKEPAD_REMOTE" \
  --session "$OUTPUT/room" --model "$ROOM_GLB"
```

For a DevHub capture, add `--devhub "$MAKEPAD_DEVHUB"` to the offscreen editor check. Set `MAKEPAD_HOME` for the configured master. The check records the instrumented process ID, window size and captured pixels alongside the edit and reopen receipts.

## Qualification

The macOS acceptance run earned **96/100**. The rubric gives four points to each of 25 checks. Creation and interchange, polygon editing, room placement and Nexus execution earned 20/20 each. Interaction and recovery earned 16/20. The remaining four points require an independent first-time operator to complete the exercise unaided.

The run imported 50 named parts containing 53,144 triangles. In native Nexus Metal, G1 completed a 0.100 rad standing shoulder reach under a bounded impact. Both feet carried load for all 2,000 scored steps. The wrist finished 6.3 mm from target against a 10 mm tolerance. A separate pair of drops produced final centre heights of 0.040 m through a shelf opening and 0.540 m on the shelf. A movable convex mesh also settled at 0.540 m. Makepad headless input and offscreen rendering exercised the editor, and DevHub inspected the running process and captured its pixels.

To recompute the project score, run the editor check in both headless and offscreen modes. Include the multi-node model in both runs and enable DevHub capture for the offscreen run. Save the output of the workspace tests and contact check, then run the scorer.

```sh
python3 tools/score_mesh_editor.py --headless "$OUTPUT/headless" --offscreen "$OUTPUT/offscreen" \
  --room "$OUTPUT/room" --workspace-log "$OUTPUT/workspace-tests.log" \
  --contacts-log "$OUTPUT/contacts.log" --out "$OUTPUT/score.json"
```
