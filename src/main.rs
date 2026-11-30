//! dterm: a translucent tabbed terminal for macOS.
//!
//! This file owns the window and passes macOS events to the app state in
//! `ui`. The state is released before any call that can run a nested event
//! loop (window drag, menus, quitting).

#![allow(unused_unsafe)]

mod gfx;
mod pty;
mod store;
mod term;
mod ui;

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy,
    NSApplicationDelegate, NSAutoresizingMaskOptions, NSBackingStoreType, NSBitmapImageFileType, NSColor, NSEvent,
    NSEventModifierFlags, NSMenu, NSMenuItem, NSRequestUserAttentionType, NSScreen, NSView, NSWindow,
    NSWindowStyleMask,
};
use objc2_foundation::{
    NSDictionary, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes,
    NSSize, NSString, NSTimer,
};

use ui::{Action, App, Mods};

/// Blur radius, in points, at the top of the blur slider.
const MAX_BLUR: f64 = 40.0;

// The window server's own blur. Unlike the system glass panel it adds no
// colour of its own, so the tint slider alone decides how see-through it is.
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSMainConnectionID() -> i32;
    fn CGSSetWindowBackgroundBlurRadius(connection: i32, window: i32, radius: i32) -> i32;
}

/// Right-click menu: each title with the Command shortcut it runs.
const MENU: [(&str, char); 6] =
    [("Copy", 'c'), ("Paste", 'v'), ("Select all", 'a'), ("Clear", 'k'), ("Find", 'f'), ("Reload dterm", 'R')];

struct ViewState {
    app: RefCell<App>,
    /// Where to write a picture of the window, for testing.
    snapshot: Option<String>,
    ticks: std::cell::Cell<u32>,
    /// Number on the Dock icon: tabs that finished while unwatched.
    badge: std::cell::Cell<usize>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "DTermView"]
    #[ivars = ViewState]
    struct TermView;

    impl TermView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let size = self.bounds().size;
            if let Ok(mut app) = self.ivars().app.try_borrow_mut() {
                app.draw(size.width, size.height);
            }
        }

        #[unsafe(method(tick:))]
        fn tick(&self, _timer: Option<&AnyObject>) {
            let Some(window) = self.window() else { return };
            let Ok(mut app) = self.ivars().app.try_borrow_mut() else { return };
            let size = self.bounds().size;
            let f = window.frame();
            let frame = [f.origin.x, f.origin.y, f.size.width, f.size.height];
            let (redraw, action) = app.tick(size.width, size.height, window.isKeyWindow(), frame);
            let unseen = app.unseen();
            drop(app);
            let shown = self.ivars().badge.replace(unseen);
            if unseen != shown {
                let app = NSApplication::sharedApplication(MainThreadMarker::from(self));
                let label = (unseen > 0).then(|| NSString::from_str(&unseen.to_string()));
                app.dockTile().setBadgeLabel(label.as_deref());
                if unseen > shown {
                    app.requestUserAttention(NSRequestUserAttentionType::InformationalRequest);
                }
            }
            if redraw {
                self.setNeedsDisplay(true);
            }
            self.perform(action, None);

            let ticks = self.ivars().ticks.get() + 1;
            self.ivars().ticks.set(ticks);
            if ticks == 60 && self.ivars().snapshot.is_some() {
                if let Ok(text) = std::env::var("DTERM_SNAPSHOT_TYPE") {
                    self.ivars().app.borrow_mut().key_down(0xffff, &text.replace("\\r", "\r"), Mods::default());
                }
                std::env::var("DTERM_SNAPSHOT_KEYS").unwrap_or_default().chars().for_each(|key| self.press(key));
            }
            let reloaded = self.ivars().app.borrow().reloaded;
            if ticks == 150 && !reloaded && std::env::var_os("DTERM_SNAPSHOT_RELOAD").is_some() {
                self.press('R');
            }
            if ticks == 170 {
                if let Ok(text) = std::env::var("DTERM_SNAPSHOT_THEN") {
                    self.ivars().app.borrow_mut().key_down(0xffff, &text, Mods::default());
                }
            }
            if ticks == 200 {
                if let Ok(at) = std::env::var("DTERM_SNAPSHOT_HOVER") {
                    let p: Vec<f64> = at.split(',').filter_map(|v| v.parse().ok()).collect();
                    let cmd = Mods { cmd: true, ..Mods::default() };
                    self.ivars().app.borrow_mut().mouse_moved(p[0], p[1], cmd);
                    self.setNeedsDisplay(true);
                }
            }
            if ticks == 210 {
                if let Ok(path) = std::env::var("DTERM_SNAPSHOT_DRAG") {
                    let p: Vec<f64> = path.split(',').filter_map(|v| v.parse().ok()).collect();
                    let mut app = self.ivars().app.borrow_mut();
                    app.mouse_down(p[0], p[1], 1, 0, Mods::default());
                    for xy in p[2..].chunks(2) {
                        app.mouse_dragged(xy[0], xy[1]);
                    }
                    self.setNeedsDisplay(true);
                }
            }
            let snapshot_at = std::env::var("DTERM_SNAPSHOT_AT").ok().and_then(|at| at.parse().ok()).unwrap_or(250);
            if ticks == snapshot_at {
                if let Some(path) = &self.ivars().snapshot {
                    self.write_snapshot(path);
                }
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let chars = event.characters().map(|s| s.to_string()).unwrap_or_default();
            let action = self.ivars().app.borrow_mut().key_down(event.keyCode(), &chars, mods(event));
            self.perform(action, Some(event));
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            self.shortcut(event)
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.button_down(event, 0);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.button_down(event, 1);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            self.button_down(event, 2);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.dragged(event);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.dragged(event);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.button_up(event);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.button_up(event);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.button_up(event);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let p = self.point(event);
            self.ivars().app.borrow_mut().mouse_moved(p.x, p.y, mods(event));
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            self.ivars().app.borrow_mut().update_link(mods(event));
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let p = self.point(event);
            let precise = event.hasPreciseScrollingDeltas();
            self.ivars().app.borrow_mut().scroll(event.scrollingDeltaY(), precise, p.x, p.y, mods(event));
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(menuPick:))]
        fn menu_pick(&self, item: &NSMenuItem) {
            if let Some((_, key)) = MENU.get(item.tag() as usize) {
                self.press(*key);
            }
        }
    }
);

fn mods(event: &NSEvent) -> Mods {
    let flags = event.modifierFlags();
    Mods {
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: flags.contains(NSEventModifierFlags::Control),
        opt: flags.contains(NSEventModifierFlags::Option),
        cmd: flags.contains(NSEventModifierFlags::Command),
    }
}

impl TermView {
    fn new(mtm: MainThreadMarker, frame: NSRect, state: ViewState) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(state);
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// Runs the Command shortcut for `key`; a capital letter adds Shift.
    fn press(&self, key: char) {
        let mods = Mods { cmd: true, shift: key.is_uppercase(), ..Mods::default() };
        let action = self.ivars().app.borrow_mut().shortcut(&key.to_lowercase().to_string(), mods);
        self.perform(action.unwrap_or(Action::None), None);
        self.setNeedsDisplay(true);
    }

    /// Handles a Command shortcut. Returns false if the key isn't one.
    fn shortcut(&self, event: &NSEvent) -> bool {
        let m = mods(event);
        if !m.cmd {
            return false;
        }
        let key = event.charactersIgnoringModifiers().map(|s| s.to_string().to_lowercase()).unwrap_or_default();
        let action = self.ivars().app.borrow_mut().shortcut(&key, m);
        match action {
            Some(action) => {
                self.perform(action, Some(event));
                true
            }
            None => false,
        }
    }

    fn point(&self, event: &NSEvent) -> NSPoint {
        self.convertPoint_fromView(event.locationInWindow(), None)
    }

    fn button_down(&self, event: &NSEvent, button: u8) {
        let p = self.point(event);
        let action = self.ivars().app.borrow_mut().mouse_down(p.x, p.y, event.clickCount() as i64, button, mods(event));
        self.perform(action, Some(event));
    }

    fn dragged(&self, event: &NSEvent) {
        let p = self.point(event);
        let action = self.ivars().app.borrow_mut().mouse_dragged(p.x, p.y);
        self.perform(action, Some(event));
    }

    fn button_up(&self, event: &NSEvent) {
        let p = self.point(event);
        let action = self.ivars().app.borrow_mut().mouse_up(p.x, p.y);
        self.perform(action, Some(event));
    }

    /// Carries out what an event asked for. The app state must not be borrowed.
    fn perform(&self, action: Action, event: Option<&NSEvent>) {
        let mtm = MainThreadMarker::from(self);
        if action != Action::None || event.is_some() {
            self.setNeedsDisplay(true);
        }
        let Some(window) = self.window() else { return };
        match action {
            Action::None => {}
            Action::DragWindow => {
                if let Some(event) = event {
                    window.performWindowDragWithEvent(event);
                }
            }
            Action::Quit => NSApplication::sharedApplication(mtm).terminate(None),
            Action::Minimize => window.miniaturize(None),
            Action::Zoom => window.zoom(None),
            Action::Hide => NSApplication::sharedApplication(mtm).hide(None),
            Action::Apply => self.apply_settings(),
            Action::Reload => {
                // Leave at once: the new copy owns the shells now.
                if self.ivars().app.borrow_mut().hand_over() {
                    std::process::exit(0);
                }
            }
            Action::Menu => {
                if let Some(event) = event {
                    self.show_menu(mtm, event);
                }
            }
        }
    }

    /// Sets how strongly the window blurs what is behind it.
    fn apply_settings(&self) {
        let Some(window) = self.window() else { return };
        let radius = (self.ivars().app.borrow().settings.blur * MAX_BLUR).round() as i32;
        let failed = unsafe { CGSSetWindowBackgroundBlurRadius(CGSMainConnectionID(), window.windowNumber() as i32, radius) };
        if failed != 0 {
            eprintln!("dterm: could not set background blur (error {failed})");
        }
    }

    fn show_menu(&self, mtm: MainThreadMarker, event: &NSEvent) {
        let has_selection = self.ivars().app.borrow().has_selection();
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
        menu.setAutoenablesItems(false);
        for (i, (title, key)) in MENU.iter().enumerate() {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(title),
                    Some(sel!(menuPick:)),
                    &NSString::from_str(""),
                )
            };
            unsafe { item.setTarget(Some(self)) };
            item.setTag(i as isize);
            item.setEnabled(*key != 'c' || has_selection);
            menu.addItem(&item);
        }
        NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self);
    }

    fn write_snapshot(&self, path: &str) {
        let bounds = self.bounds();
        let Some(image) = self.bitmapImageRepForCachingDisplayInRect(bounds) else { return };
        self.cacheDisplayInRect_toBitmapImageRep(bounds, &image);
        let png = unsafe { image.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
        if let Some(png) = png {
            png.writeToFile_atomically(&NSString::from_str(path), true);
        }
    }
}

define_class!(
    // A window without a title bar refuses keyboard focus unless told otherwise.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "DTermWindow"]
    struct Window;

    impl Window {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            true
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "DTermDelegate"]
    #[ivars = Retained<TermView>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _notification: &NSNotification) {
            if let Ok(mut app) = self.ivars().ivars().app.try_borrow_mut() {
                app.save();
            }
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn quit_after_last_window(&self, _app: &NSApplication) -> bool {
            true
        }
    }
);

/// The saved window position if it is still on a screen, else a centred default.
fn window_frame(mtm: MainThreadMarker, saved: Option<[f64; 4]>) -> NSRect {
    let screen = NSScreen::mainScreen(mtm).map(|s| s.visibleFrame());
    if let Some([x, y, w, h]) = saved {
        let on_screen = NSScreen::screens(mtm).iter().any(|s| {
            let f = s.frame();
            x < f.origin.x + f.size.width - 40.0
                && x + w > f.origin.x + 40.0
                && y < f.origin.y + f.size.height - 40.0
                && y + h > f.origin.y + 40.0
        });
        if on_screen && w >= 200.0 && h >= 120.0 {
            return NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        }
    }
    let (w, h) = (920.0, 580.0);
    let origin = match screen {
        Some(s) => NSPoint::new(s.origin.x + (s.size.width - w) / 2.0, s.origin.y + (s.size.height - h) / 2.0),
        None => NSPoint::new(120.0, 120.0),
    };
    NSRect::new(origin, NSSize::new(w, h))
}

fn main() {
    let mtm = MainThreadMarker::new().expect("must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

    let saved = store::load();
    let frame = window_frame(mtm, saved.frame);
    let content = NSRect::new(NSPoint::new(0.0, 0.0), frame.size);

    // No title bar: square corners and nothing but our own drawing.
    let style = NSWindowStyleMask::Resizable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::Closable;
    let window: Retained<Window> = unsafe {
        msg_send![
            Window::alloc(mtm),
            initWithContentRect: frame,
            styleMask: style,
            backing: NSBackingStoreType::Buffered,
            defer: false,
        ]
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setHasShadow(true);
    window.setContentMinSize(NSSize::new(420.0, 240.0));
    window.setAcceptsMouseMovedEvents(true);
    window.setTitle(&NSString::from_str("dterm"));

    let fill = NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable;
    let state = ViewState {
        app: RefCell::new(App::new(saved, frame.size.width, frame.size.height)),
        snapshot: std::env::var("DTERM_SNAPSHOT").ok(),
        ticks: std::cell::Cell::new(0),
        badge: std::cell::Cell::new(0),
    };
    let view = TermView::new(mtm, content, state);
    view.setAutoresizingMask(fill);

    window.setContentView(Some(&view));
    window.makeFirstResponder(Some(&view));

    let delegate: Retained<Delegate> = {
        let this = Delegate::alloc(mtm).set_ivars(view.clone());
        unsafe { msg_send![super(this), init] }
    };
    app.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*delegate)));

    let timer = unsafe {
        NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(0.01, &view, sel!(tick:), None, true)
    };
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };

    window.makeKeyAndOrderFront(None);
    view.apply_settings();
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    app.run();
}
