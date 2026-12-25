#import <AppKit/AppKit.h>
#import <CoreServices/CoreServices.h>
#include <fcntl.h>
#include <math.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include "graft_mac.h"

// ---- wake pipe

static int g_pipe[2] = {-1, -1};
static pthread_once_t g_pipe_once = PTHREAD_ONCE_INIT;

static void pipe_open(void) {
    if (pipe(g_pipe) != 0) { g_pipe[0] = g_pipe[1] = -1; return; }
    for (int i = 0; i < 2; i++) {
        fcntl(g_pipe[i], F_SETFL, fcntl(g_pipe[i], F_GETFL) | O_NONBLOCK);
        fcntl(g_pipe[i], F_SETFD, FD_CLOEXEC);
    }
}

int32_t graft_wake_fd(void) { pthread_once(&g_pipe_once, pipe_open); return g_pipe[0]; }

void graft_wake_signal(void) {
    pthread_once(&g_pipe_once, pipe_open);
    uint8_t b = 1;
    // A full pipe already holds a wake-up, so a short write loses nothing.
    if (g_pipe[1] >= 0) (void)!write(g_pipe[1], &b, 1);
}

void graft_wake_drain(void) {
    uint8_t buf[256];
    while (g_pipe[0] >= 0 && read(g_pipe[0], buf, sizeof buf) > 0) {}
}

// ---- right click

extern uint64_t blood_ui_post_event(uint64_t host, uint64_t kind, uint64_t mods, int64_t a, int64_t b);

enum { EV_DOWN = 4, EV_UP = 5, BUTTON_RIGHT = 1 << 16 };
static uint64_t g_host = 0;
static id g_monitor = nil;

static uint64_t ui_mods(NSEventModifierFlags f) {
    // UI_MOD_CMD, UI_MOD_SHIFT, UI_MOD_OPT and UI_MOD_CTRL in pkg/ui/ui_host_abi.h.
    return ((f & NSEventModifierFlagCommand) ? 1u : 0u) | ((f & NSEventModifierFlagShift) ? 2u : 0u)
         | ((f & NSEventModifierFlagOption) ? 4u : 0u) | ((f & NSEventModifierFlagControl) ? 8u : 0u);
}

void graft_attach_window(uint64_t host) {
    g_host = host;
    if (g_monitor) return;
    [NSDistributedNotificationCenter.defaultCenter addObserverForName:@"AppleInterfaceThemeChangedNotification" object:nil queue:nil
                                                           usingBlock:^(NSNotification *n) { (void)n; graft_wake_signal(); }];
    g_monitor = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskRightMouseDown | NSEventMaskRightMouseUp
                                                      handler:^NSEvent *(NSEvent *e) {
        NSView *view = e.window.contentView;
        if (!view || !g_host) return e;
        NSPoint p = [view convertPoint:e.locationInWindow fromView:nil];
        if (!NSPointInRect(p, view.bounds)) return e;
        double y = view.isFlipped ? p.y : view.bounds.size.height - p.y;
        uint64_t kind = e.type == NSEventTypeRightMouseDown ? EV_DOWN : EV_UP;
        blood_ui_post_event(g_host, kind, ui_mods(e.modifierFlags) | BUTTON_RIGHT, lround(p.x * 16.0), lround(y * 16.0));
        return nil;
    }];
}

// ---- title bar

// `ui` runs a window's content under its title bar, where the traffic lights would cover the toolbar.
// This gives the title bar its own strip above the content, painted `rgb`.
void graft_title_bar(uint32_t rgb) {
    NSColor *color = [NSColor colorWithSRGBRed:((rgb >> 16) & 255) / 255.0 green:((rgb >> 8) & 255) / 255.0
                                          blue:(rgb & 255) / 255.0 alpha:1.0];
    for (NSWindow *w in NSApp.windows) {
        if (!(w.styleMask & NSWindowStyleMaskTitled) || [w isKindOfClass:NSPanel.class]) continue;
        w.backgroundColor = color;
        if (!(w.styleMask & NSWindowStyleMaskFullSizeContentView)) continue;
        NSResponder *first = w.firstResponder;
        w.styleMask &= ~NSWindowStyleMaskFullSizeContentView;
        [w makeFirstResponder:first];
    }
}

// ---- menu bar

enum { MENU_QUEUE = 64 };
static uint32_t g_chosen[MENU_QUEUE];
static unsigned g_chosen_n = 0;

@interface GraftMenuTarget : NSObject
@end
@implementation GraftMenuTarget
- (void)pick:(NSMenuItem *)item {
    if (g_chosen_n < MENU_QUEUE) g_chosen[g_chosen_n++] = (uint32_t)item.tag;
    graft_wake_signal();
}
@end
static GraftMenuTarget *g_target = nil;

uint32_t graft_menu_take(void) {
    if (g_chosen_n == 0) return 0;
    uint32_t id = g_chosen[0];
    memmove(g_chosen, g_chosen + 1, --g_chosen_n * sizeof g_chosen[0]);
    return id;
}

static NSString *text(const uint8_t *p, size_t n) {
    return n ? [[NSString alloc] initWithBytes:p length:n encoding:NSUTF8StringEncoding] : @"";
}

// The menus `ui` installs at launch (App, Edit, View, Window) keep their own items; Graft's menus
// go between them, and a menu that already exists by title gets Graft's items on top.
int32_t graft_menu_set(const uint8_t *spec, size_t len) {
    NSMenu *bar = NSApp.mainMenu;
    if (!bar) return 0;
    if (!g_target) g_target = [GraftMenuTarget new];
    for (NSMenuItem *top in bar.itemArray.copy) {
        if (top.tag == -77) { [bar removeItem:top]; continue; }
        for (NSMenuItem *it in top.submenu.itemArray.copy) {
            if ([it.representedObject isEqual:@"graft"]) [top.submenu removeItem:it];
        }
    }
    NSMenu *menu = nil;
    NSInteger at = 0, insert = 1;
    for (NSString *row in [text(spec, len) componentsSeparatedByString:@"\n"]) {
        NSArray<NSString *> *f = [row componentsSeparatedByString:@"\t"];
        if ([f[0] isEqual:@"menu"] && f.count > 1) {
            NSInteger found = -1;
            for (NSInteger i = 0; i < bar.numberOfItems; i++) {
                NSMenuItem *top = [bar itemAtIndex:i];
                if ([top.submenu.title isEqual:f[1]] || (i == 0 && [f[1] isEqual:@"Graft"])) { found = i; break; }
            }
            if (found < 0) {
                NSMenuItem *top = [[NSMenuItem alloc] initWithTitle:f[1] action:NULL keyEquivalent:@""];
                top.tag = -77;
                top.submenu = [[NSMenu alloc] initWithTitle:f[1]];
                [bar insertItem:top atIndex:insert];
                found = insert;
            }
            insert = found + 1;
            menu = [bar itemAtIndex:found].submenu;
            menu.autoenablesItems = [bar itemAtIndex:found].tag != -77;
            at = 0;
        } else if (menu && [f[0] isEqual:@"line"]) {
            NSMenuItem *line = [NSMenuItem separatorItem];
            line.representedObject = @"graft";
            [menu insertItem:line atIndex:at++];
        } else if (menu && f.count == 6) {
            NSMenuItem *it = [[NSMenuItem alloc] initWithTitle:f[2] action:@selector(pick:) keyEquivalent:f[3]];
            int mods = f[4].intValue, flags = f[5].intValue;
            it.keyEquivalentModifierMask = NSEventModifierFlagCommand | ((mods & 1) ? NSEventModifierFlagShift : 0)
                | ((mods & 2) ? NSEventModifierFlagOption : 0) | ((mods & 4) ? NSEventModifierFlagControl : 0);
            it.target = (flags & 1) ? g_target : nil;
            it.enabled = (flags & 1) != 0;
            it.state = (flags & 2) ? NSControlStateValueOn : NSControlStateValueOff;
            it.tag = f[1].integerValue;
            it.representedObject = @"graft";
            [menu insertItem:it atIndex:at++];
        }
    }
    return 1;
}

// ---- file watching

static FSEventStreamRef g_stream = NULL;
static pthread_mutex_t g_watch_mu = PTHREAD_MUTEX_INITIALIZER;
static NSMutableData *g_changed = nil;
static bool g_lost = false;
enum { WATCH_MAX = 1 << 20 };

static void on_fs(ConstFSEventStreamRef s, void *info, size_t n, void *paths, const FSEventStreamEventFlags *flags,
                  const FSEventStreamEventId *ids) {
    (void)s; (void)info; (void)ids;
    char **p = paths;
    pthread_mutex_lock(&g_watch_mu);
    for (size_t i = 0; i < n; i++) {
        size_t len = strlen(p[i]) + 1;
        if ((flags[i] & kFSEventStreamEventFlagMustScanSubDirs) || g_changed.length + len > WATCH_MAX) g_lost = true;
        else [g_changed appendBytes:p[i] length:len];
    }
    pthread_mutex_unlock(&g_watch_mu);
    graft_wake_signal();
}

void graft_watch_stop(void) {
    if (g_stream) {
        FSEventStreamStop(g_stream);
        FSEventStreamInvalidate(g_stream);
        FSEventStreamRelease(g_stream);
        g_stream = NULL;
    }
    pthread_mutex_lock(&g_watch_mu);
    g_changed = [NSMutableData new];
    g_lost = false;
    pthread_mutex_unlock(&g_watch_mu);
}

int32_t graft_watch_start(const uint8_t *paths, size_t len) {
    graft_watch_stop();
    @autoreleasepool {
        NSMutableArray *list = [NSMutableArray new];
        for (NSString *p in [text(paths, len) componentsSeparatedByString:@"\0"]) if (p.length) [list addObject:p];
        if (!list.count) return 0;
        FSEventStreamContext ctx = {0};
        g_stream = FSEventStreamCreate(NULL, on_fs, &ctx, (__bridge CFArrayRef)list, kFSEventStreamEventIdSinceNow, 0.1,
                                       kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagNoDefer);
        if (!g_stream) return 0;
        static dispatch_queue_t q;
        static dispatch_once_t once;
        dispatch_once(&once, ^{ q = dispatch_queue_create("graft.watch", DISPATCH_QUEUE_SERIAL); });
        FSEventStreamSetDispatchQueue(g_stream, q);
        if (!FSEventStreamStart(g_stream)) { graft_watch_stop(); return 0; }
    }
    return 1;
}

size_t graft_watch_take(uint8_t *out, size_t cap, int32_t *lost) {
    pthread_mutex_lock(&g_watch_mu);
    size_t n = g_changed.length;
    *lost = g_lost || n > cap;
    if (n > cap) n = 0;
    if (n) memcpy(out, g_changed.bytes, n);
    [g_changed setLength:0];
    g_lost = false;
    pthread_mutex_unlock(&g_watch_mu);
    return n;
}

// ---- the rest

int32_t graft_system_dark(void) {
    NSString *style = [NSUserDefaults.standardUserDefaults stringForKey:@"AppleInterfaceStyle"];
    return [style isEqualToString:@"Dark"] ? 1 : 0;
}

size_t graft_resource_dir(uint8_t *out, size_t cap) {
    NSData *path = [NSBundle.mainBundle.resourcePath dataUsingEncoding:NSUTF8StringEncoding];
    if (!path || path.length > cap) return 0;
    memcpy(out, path.bytes, path.length);
    return path.length;
}

void graft_exit(int32_t code) { _exit(code); }
