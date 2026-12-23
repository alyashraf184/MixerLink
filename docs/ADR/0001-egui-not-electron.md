# 1. Native window (egui) instead of Electron

**Decision.** The window is drawn by `eframe`/`egui` with OpenGL.
**Why.** FL Studio and plugins already use a lot of memory and CPU. Electron ships a whole
browser, which is heavy and is a large attack surface. One language also means one set of
dependencies to audit. The old prototype was Electron.
**Cost.** Less native-looking widgets, and we draw the styling ourselves.
