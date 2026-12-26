// Host features Graft needs that pkg/ui does not deliver: a menu bar, right clicks, a wake pipe
// for worker threads and recursive file watching. Strings are (pointer, length) UTF-8.
#pragma once
#include <stddef.h>
#include <stdint.h>

// Wake pipe. Any thread may signal it; the UI loop watches the read end.
int32_t graft_wake_fd(void);
void graft_wake_signal(void);
void graft_wake_drain(void);

// Forwards right clicks in the window as `ui` pointer events on `host`, and signals the wake pipe
// when the system switches between light and dark or the window enters or leaves full screen.
// Also makes the toolbar, the top `toolbar_h` points, move the window like a title bar.
void graft_attach_window(uint64_t host, double toolbar_h);
// The part of the toolbar from `x0` to `x1` that holds no control, where a double click zooms.
void graft_toolbar_blank(double x0, double x1);
// Points the window's own buttons take from the toolbar's left, 0 in full screen.
double graft_window_buttons_w(void);

// Menu bar. `spec` is one record per line: "menu\tTitle", "item\tid\tTitle\tkey\tmods\tflags" or "line".
// mods: 1 shift, 2 option, 4 control (command is always held). flags: 1 enabled, 2 checked.
int32_t graft_menu_set(const uint8_t *spec, size_t len);
// The next chosen item id, or 0 when none is waiting.
uint32_t graft_menu_take(void);

// Watches `paths` (NUL-separated) recursively, replacing any earlier watch, and signals the wake pipe
// on changes. Returns 1 on success.
int32_t graft_watch_start(const uint8_t *paths, size_t len);
void graft_watch_stop(void);
// Copies up to `cap` bytes of NUL-separated changed paths and returns the bytes written.
// `*lost` is set to 1 when events were dropped and a full refresh is needed.
size_t graft_watch_take(uint8_t *out, size_t cap, int32_t *lost);

// 1 when macOS is in Dark Mode.
int32_t graft_system_dark(void);
// Writes the folder holding the app's resources to `out` and returns its length, 0 on failure.
size_t graft_resource_dir(uint8_t *out, size_t cap);
// Leaves at once, without waiting for a worker that is still talking to the network.
void graft_exit(int32_t code);
