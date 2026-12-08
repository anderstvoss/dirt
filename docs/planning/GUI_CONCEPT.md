# GUI concept reference

> Historical visual reference, not a design decision. The GUI is roadmap
> stage 5, after headless 1.0. Toolkit, layout and actions remain open.

![Static GUI concept](gui-concept.svg)

The image is a static reconstruction of an earlier conversation mockup. It is
not a screenshot of implemented software, and no control in it works. It
predates the DIRT name, so it shows the earlier working name WorkspaceState
and the earlier term checkpoint for a capture.

It illustrates the intended late-stage surface:

- Tracked top-level folders as datasets, with size and backend.
- Repositories (local, NAS, remote) with availability per capture.
- A branching capture history with optional labels.
- Capture details with browse, fork and restore actions.

Earlier planning listed these GUI actions: register and select a tracked
folder, inspect the tree, capture, fork, tag or name, restore, remove or
evict, and replace a selected capture with a new descendant. Native toolkits
(SwiftUI, WinUI, a Linux toolkit) and a web-view shell were both considered.
The choice is deferred until the CLI, library and daemon operations are
stable. The core takes no GUI toolkit dependency.
