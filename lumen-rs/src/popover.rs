//! Native macOS floating popover panel with embedded WebKit WKWebView.

use std::sync::mpsc::Sender;
use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSEvent, NSPanel, NSScreen, NSView, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSNumber, NSObject, NSPoint, NSRect, NSSize, NSString};

use crate::ipc::{Cmd, Event};

define_class!(
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "LumenPanel"]
    pub struct LumenPanel;

    impl LumenPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PopoverWindowDelegate"]
    pub struct PopoverWindowDelegate;

    impl PopoverWindowDelegate {
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, notification: *const AnyObject) {
            unsafe {
                let win: *mut AnyObject = msg_send![notification, object];
                if !win.is_null() {
                    let _: () = msg_send![win, orderOut: std::ptr::null::<AnyObject>()];
                }
            }
        }
    }
);

/// Open `url` in the user's default browser. Returns false if the string was
/// not a URL NSURL would accept.
fn open_in_browser(url: &str) -> bool {
    let ns_string = NSString::from_str(url);
    let Some(nsurl) = objc2_foundation::NSURL::URLWithString(&ns_string) else {
        return false;
    };
    let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
    unsafe { msg_send![&*workspace, openURL: &*nsurl] }
}

fn is_external(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Read `-[WKNavigationAction request].URL.absoluteString` as a Rust String.
///
/// # Safety
/// `action` must be a live WKNavigationAction.
unsafe fn action_url(action: *const AnyObject) -> Option<String> {
    unsafe {
        if action.is_null() {
            return None;
        }
        let request: *mut AnyObject = msg_send![action, request];
        if request.is_null() {
            return None;
        }
        let url: *mut AnyObject = msg_send![request, URL];
        if url.is_null() {
            return None;
        }
        let url_string: *mut AnyObject = msg_send![url, absoluteString];
        if url_string.is_null() {
            return None;
        }
        let utf8: *const std::ffi::c_char = msg_send![url_string, UTF8String];
        if utf8.is_null() {
            return None;
        }
        Some(
            std::ffi::CStr::from_ptr(utf8)
                .to_string_lossy()
                .into_owned(),
        )
    }
}

// WKNavigationDelegate + WKUIDelegate, so links open in the system browser.
//
// Two separate paths matter here, and only handling the first is why the
// pairing screen's links did nothing:
//
//  1. `decidePolicyForNavigationAction:` covers same-tab navigation.
//  2. `target="_blank"` (and `window.open`) never reaches (1) at all. WebKit
//     asks the *UI* delegate for a new webview via
//     `createWebViewWithConfiguration:`. With no UI delegate set, the request
//     is dropped silently -- no delegate call, no error, no navigation.
//
// Both of the pairing screen's links are `target="_blank"`, so (2) is the one
// that actually had to exist.
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LumenNavigationDelegate"]
    pub struct LumenNavigationDelegate;

    impl LumenNavigationDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(
            &self,
            _webview: *const AnyObject,
            navigation_action: *const AnyObject,
            decision_handler: *const AnyObject,
        ) {
            unsafe {
                // The decision handler is a block: void (^)(WKNavigationActionPolicy),
                // where the policy is a raw NSInteger (0 = Cancel, 1 = Allow).
                //
                // It is NOT an object and has no `callWithPolicy:` selector --
                // `msg_send![handler, callWithPolicy:]` aborts the process with
                // "method not found". It has to be invoked through its block
                // invoke pointer, which is what block2's `Block::call` does.
                let invoke = |policy: i64| {
                    if decision_handler.is_null() {
                        return;
                    }
                    let block = &*(decision_handler as *const block2::Block<dyn Fn(i64)>);
                    block.call((policy,));
                };

                // A null action is not something we can reason about; let
                // WebKit do its default rather than cancelling blind.
                let Some(url) = action_url(navigation_action) else {
                    invoke(WK_NAV_POLICY_ALLOW);
                    return;
                };

                if is_external(&url) {
                    open_in_browser(&url);
                    invoke(WK_NAV_POLICY_CANCEL);
                } else {
                    invoke(WK_NAV_POLICY_ALLOW);
                }
            }
        }

        /// `target="_blank"` / `window.open` land here, not in the policy
        /// method above. We have no second webview to give WebKit, so the
        /// contract is: open it ourselves, return nil, and WebKit discards the
        /// request without showing an error.
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            _webview: *const AnyObject,
            _configuration: *const AnyObject,
            navigation_action: *const AnyObject,
            _window_features: *const AnyObject,
        ) -> *mut AnyObject {
            unsafe {
                if let Some(url) = action_url(navigation_action) {
                    if is_external(&url) {
                        open_in_browser(&url);
                    }
                }
            }
            std::ptr::null_mut()
        }
    }
);

/// `WKNavigationActionPolicy` raw values. Declared here because the enum lives
/// in WebKit, which this crate reaches through `dlopen` rather than a typed
/// binding.
const WK_NAV_POLICY_CANCEL: i64 = 0;
const WK_NAV_POLICY_ALLOW: i64 = 1;

pub struct MessageHandlerIvars {
    tx: Mutex<Option<Sender<Cmd>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LumenScriptMessageHandler"]
    #[ivars = MessageHandlerIvars]
    pub struct LumenScriptMessageHandler;

    impl LumenScriptMessageHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive_script_message(&self, _ucc: *const AnyObject, msg: *const AnyObject) {
            unsafe {
                let body: *mut AnyObject = msg_send![msg, body];
                if body.is_null() {
                    return;
                }
                let ns_string_cls = AnyClass::get(c"NSString").unwrap();
                let is_string: bool = msg_send![body, isKindOfClass: ns_string_cls];
                if is_string {
                    let utf8: *const std::ffi::c_char = msg_send![body, UTF8String];
                    if !utf8.is_null() {
                        let s = std::ffi::CStr::from_ptr(utf8).to_string_lossy();
                        // Never echo the payload: SaveDeviceKey carries the local
                        // key, and stderr of a bundled app is readable from the
                        // unified log by any local user.
                        match Cmd::from_json(&s) {
                            Ok(cmd) => {
                                if let Some(tx) = self.ivars().tx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                                    let _ = tx.send(cmd);
                                }
                            }
                            Err(e) => eprintln!("dropping unparseable UI command: {e}"),
                        }
                    }
                }
            }
        }
    }
);

extern "C" {
    fn dlopen(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> *mut std::ffi::c_void;
}

fn ensure_webkit_loaded() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        dlopen(
            c"/System/Library/Frameworks/WebKit.framework/WebKit".as_ptr(),
            1,
        );
    });
}

pub struct PopoverPanel {
    pub panel: Retained<LumenPanel>,
    pub webview: *mut AnyObject,
    _handler: Retained<LumenScriptMessageHandler>,
    _delegate: Retained<PopoverWindowDelegate>,
    _nav_delegate: Retained<LumenNavigationDelegate>,
}

unsafe impl Send for PopoverPanel {}
unsafe impl Sync for PopoverPanel {}

impl PopoverPanel {
    pub const WIDTH: f64 = 360.0;
    pub const HEIGHT: f64 = 480.0;

    pub fn new(mtm: MainThreadMarker, tx: Sender<Cmd>, device_name: &str) -> Self {
        ensure_webkit_loaded();

        let handler = mtm.alloc().set_ivars(MessageHandlerIvars {
            tx: Mutex::new(Some(tx)),
        });
        let handler: Retained<LumenScriptMessageHandler> =
            unsafe { msg_send![super(handler), init] };

        // 1. Build WKUserContentController and register "lumen"
        let ucc_cls =
            AnyClass::get(c"WKUserContentController").expect("WKUserContentController class");
        let ucc: *mut AnyObject = unsafe { msg_send![ucc_cls, new] };
        let handler_name = NSString::from_str("lumen");
        unsafe {
            let _: () = msg_send![ucc, addScriptMessageHandler: &*handler, name: &*handler_name];
        }

        // 2. Build WKWebViewConfiguration
        let config_cls =
            AnyClass::get(c"WKWebViewConfiguration").expect("WKWebViewConfiguration class");
        let config: *mut AnyObject = unsafe { msg_send![config_cls, new] };
        unsafe {
            let _: () = msg_send![config, setUserContentController: ucc];
        }

        // 3. Build WKWebView
        let webview_cls = AnyClass::get(c"WKWebView").expect("WKWebView class");
        let webview_alloc: *mut AnyObject = unsafe { msg_send![webview_cls, alloc] };
        let webview_frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(Self::WIDTH, Self::HEIGHT),
        );
        let webview: *mut AnyObject = unsafe {
            msg_send![webview_alloc, initWithFrame: webview_frame, configuration: config]
        };

        // Enable transparent webview background for frosted glass effect.
        // KVC takes an object, not a raw bool: handing `false` straight to
        // `setValue:forKey:` makes objc2 panic on the type check, and a panic
        // raised from an Objective-C message send cannot unwind.
        unsafe {
            let false_flag = NSNumber::numberWithBool(false);
            let draws_bg = NSString::from_str("drawsBackground");
            let _: () = msg_send![webview, setValue: &*false_flag, forKey: &*draws_bg];
        }

        // Set navigation + UI delegates, so links open in the system browser.
        // The UI delegate is not optional: `target="_blank"` is routed to
        // `createWebViewWithConfiguration:`, and without a UI delegate WebKit
        // drops those clicks without telling anyone.
        let nav_delegate = mtm.alloc::<LumenNavigationDelegate>().set_ivars(());
        let nav_delegate: Retained<LumenNavigationDelegate> =
            unsafe { msg_send![super(nav_delegate), init] };
        unsafe {
            let _: () = msg_send![webview, setNavigationDelegate: &*nav_delegate];
            let _: () = msg_send![webview, setUIDelegate: &*nav_delegate];
        }

        // Load the HTML content.
        //
        // LUMEN_UI_DEV=1 unlocks the offline gate so the controls can be
        // exercised without a light on the network. It is read here and
        // injected as a global, because the page has no other way to learn it:
        // the webview is loaded from a string, so there is no query string and
        // no environment of its own.
        let html_content = include_str!("popover.html");
        let html_content = if std::env::var_os("LUMEN_UI_DEV").is_some() {
            html_content.replacen(
                "<script>",
                "<script>window.__LUMEN_UI_DEV = true;</script>\n<script>",
                1,
            )
        } else {
            html_content.to_string()
        };
        let html_ns = NSString::from_str(&html_content);
        unsafe {
            // Returns the WKNavigation, not void. Declaring it as void made the
            // runtime message check abort on the wrong return type.
            let _: *mut AnyObject = msg_send![
                webview,
                loadHTMLString: &*html_ns,
                baseURL: std::ptr::null::<AnyObject>()
            ];
        }

        // 4. Create floating borderless LumenPanel
        let style_mask = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        let panel_alloc = mtm.alloc::<LumenPanel>().set_ivars(());
        let panel: Retained<LumenPanel> = unsafe {
            msg_send![
                super(panel_alloc),
                initWithContentRect: webview_frame,
                styleMask: style_mask,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        };

        panel.setFloatingPanel(true);
        panel.setLevel(1000); // Floating above normal windows
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        // No native window shadow. AppKit draws it around the *window* rect,
        // which is a 360x480 rectangle, while the visible card is a rounded
        // rect inset 10px inside it. The two shapes disagree at the corners,
        // and the rectangle's corners showed as stray arcs past the curve.
        // The card draws its own shadow in CSS, which follows the radius.
        panel.setHasShadow(false);
        panel.setHidesOnDeactivate(false);

        // Window delegate for auto-closing when clicking outside
        let delegate_alloc = mtm.alloc::<PopoverWindowDelegate>().set_ivars(());
        let delegate: Retained<PopoverWindowDelegate> =
            unsafe { msg_send![super(delegate_alloc), init] };
        let _: () = unsafe { msg_send![&*panel, setDelegate: &*delegate] };

        // Attach webview as content view
        unsafe {
            let ns_view: &NSView = &*(webview as *const NSView);
            panel.setContentView(Some(ns_view));
        }

        let this = Self {
            panel,
            webview,
            _handler: handler,
            _delegate: delegate,
            _nav_delegate: nav_delegate,
        };

        this.set_device_name(device_name);
        this
    }

    pub fn set_device_name(&self, name: &str) {
        let escaped = serde_json::to_string(name).unwrap_or_else(|_| "\"Smart Light\"".into());
        let js = format!(
            "if (window.setDeviceName) window.setDeviceName({});",
            escaped
        );
        self.evaluate_js(&js);
    }

    pub fn send_event(&self, event: &Event) {
        if let Ok(json) = event.to_json() {
            // The handshake means this should always find a handler. The guard
            // stays as a boundary check, but it reports the drop instead of
            // swallowing it -- silence here is what made the first-load bug
            // invisible in the first place.
            let js = format!(
                "if (window.onLumenEvent) {{ window.onLumenEvent({json}); }} \
                 else {{ console.error('Lumen event dropped before ready:', {json}); }}"
            );
            self.evaluate_js(&js);
        }
    }

    pub fn evaluate_js(&self, js: &str) {
        let script = NSString::from_str(js);
        unsafe {
            let _: () = msg_send![
                self.webview,
                evaluateJavaScript: &*script,
                completionHandler: std::ptr::null::<AnyObject>()
            ];
        }
    }

    pub fn is_visible(&self) -> bool {
        self.panel.isVisible()
    }

    /// The webview as an `NSView`, for anchoring the right-click menu.
    pub fn ns_view(&self) -> &NSView {
        unsafe { &*(self.webview as *const NSView) }
    }

    pub fn toggle(&self, mtm: MainThreadMarker) {
        if self.is_visible() {
            self.hide();
        } else {
            self.show(mtm);
        }
    }

    pub fn show(&self, mtm: MainThreadMarker) {
        let mouse = NSEvent::mouseLocation();
        let screen = NSScreen::mainScreen(mtm);

        let (screen_origin_x, screen_width, menu_bar_bottom) = if let Some(s) = screen {
            let vis = s.visibleFrame();
            (vis.origin.x, vis.size.width, vis.origin.y + vis.size.height)
        } else {
            (0.0, 1920.0, 1080.0)
        };

        let x = (mouse.x - Self::WIDTH / 2.0)
            .max(screen_origin_x + 8.0)
            .min(screen_origin_x + screen_width - Self::WIDTH - 8.0);
        let y = menu_bar_bottom - Self::HEIGHT - 6.0;

        let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(Self::WIDTH, Self::HEIGHT));
        self.panel.setFrame_display(frame, true);
        self.panel.makeKeyAndOrderFront(None);
    }

    pub fn hide(&self) {
        self.panel.orderOut(None);
    }

    /// Resize the panel to `height`, keeping it anchored under the menu bar.
    ///
    /// Only the main thread may move a window, so the run loop calls this with
    /// the height the page measured. The width never changes: the layout is
    /// built for one width, and letting it vary would reflow every tab.
    pub fn set_height(&self, mtm: MainThreadMarker, height: f64) {
        let frame = self.panel.frame();
        // Clamp against the space actually available between the menu bar and
        // the Dock, so a tall Settings card cannot push the panel off screen.
        let (top, max_height) = match NSScreen::mainScreen(mtm) {
            Some(s) => {
                let vis = s.visibleFrame();
                let menu_bar_bottom = vis.origin.y + vis.size.height;
                (menu_bar_bottom - 6.0, (vis.size.height - 12.0).max(320.0))
            }
            None => (frame.origin.y + frame.size.height, height),
        };
        let height = height.min(max_height);
        if (frame.size.height - height).abs() < 0.5 {
            return;
        }
        // Keep the top edge pinned where it is: growing downward is what a menu
        // bar popover is expected to do.
        let new_frame = NSRect::new(
            NSPoint::new(frame.origin.x, top - height),
            NSSize::new(Self::WIDTH, height),
        );
        self.panel.setFrame_display(new_frame, true);
    }
}

#[cfg(test)]
mod tests {
    /// Every external link in the page is `target="_blank"`, which WebKit routes
    /// to the UI delegate's `createWebViewWithConfiguration:` -- *not* to
    /// `decidePolicyForNavigationAction:`. With no UI delegate set, those clicks
    /// are dropped silently: no callback, no error, nothing happens. The policy
    /// method alone looks correct and does nothing for these links, so both the
    /// delegate method and the `setUIDelegate:` call have to be present.
    #[test]
    fn blank_target_links_need_a_ui_delegate() {
        let source = include_str!("popover.rs");
        let html = include_str!("popover.html");

        assert!(
            html.contains(r#"target="_blank""#),
            "if the page stops using target=_blank this test is moot, and the \
             UI delegate below may no longer be needed"
        );

        assert!(
            source.contains("createWebViewWithConfiguration:forNavigationAction:windowFeatures:"),
            "target=_blank links need the UI delegate method, or the click is \
             dropped without any callback"
        );

        // Match the call form, not the prose in the comments above.
        let set_ui = format!("msg_send![{}webview, setUIDelegate:", "");
        assert!(
            source.contains(&set_ui),
            "the UI delegate method only runs if the webview has a UI delegate"
        );
    }

    /// The decision handler is a block taking a raw NSInteger, not an object.
    /// `msg_send![handler, callWithPolicy:]` aborts the process with
    /// "method not found", so the block has to be invoked through block2.
    #[test]
    fn the_decision_handler_is_invoked_as_a_block() {
        let source = include_str!("popover.rs");

        // Built at runtime so the assert's own text cannot match itself.
        let needle = format!("msg_send![{}handler, callWithPolicy", "decision_");
        assert!(
            !source.contains(&needle),
            "blocks have no callWithPolicy: selector; msg_send! on one aborts"
        );
        assert!(
            source.contains("block2::Block<dyn Fn(i64)>"),
            "the decision handler must be invoked as a block taking the policy"
        );
    }

    /// `Event` is adjacently tagged (`{"type": ..., "payload": {...}}`), so a
    /// struct variant's fields are under `payload` -- not on the envelope. The
    /// pairing UI once read `event.paired` / `event.ok` directly, which is
    /// `undefined` at runtime and made every save look unsuccessful. These two
    /// branches are the ones the page cannot afford to get wrong.
    #[test]
    fn pairing_event_handlers_unwrap_the_payload() {
        let html = include_str!("popover.html");

        for kind in ["PairingState", "KeySaved"] {
            let marker = format!("event.type === '{kind}'");
            let start = html
                .find(&marker)
                .unwrap_or_else(|| panic!("popover.html has no {kind} handler"));
            let rest = &html[start + marker.len()..];
            let end = rest.find("} else if (event.type ===").unwrap_or(rest.len());
            let branch = &rest[..end];

            assert!(
                branch.contains("event.payload"),
                "the {kind} branch must read fields from event.payload; \
                 reading them off the envelope leaves them undefined"
            );
        }
    }

    /// Every function the page calls must exist.
    ///
    /// `showTab` called `placeThumb`, which was never defined, so switching to
    /// the Colour tab threw a ReferenceError. `satSlider` was a bare identifier
    /// left behind when its element was removed, and it threw at startup --
    /// before the `Ready` handshake, which meant Rust never pushed any state.
    /// A throw in this script is not a cosmetic problem: it silently disables
    /// whatever came after it.
    #[test]
    fn the_page_does_not_call_functions_it_never_defines() {
        let html = include_str!("popover.html");
        let script = html
            .split_once("<script>")
            .expect("popover.html has a script block")
            .1;

        for name in ["placeThumb", "satSlider"] {
            assert!(
                !script.contains(name),
                "popover.html still references `{name}`, which is not defined; \
                 it throws at runtime and aborts the rest of the script"
            );
        }
    }

    /// The colour picker must expose all three HSV channels.
    ///
    /// The wheel sets hue and saturation; value was a hardcoded `const 100`, so
    /// the picker could not darken a colour at all and every SetColour went out
    /// fully lit.
    #[test]
    fn the_colour_picker_sends_a_real_value_channel() {
        let html = include_str!("popover.html");

        assert!(
            !html.contains("const colourVal = 100"),
            "colourVal must be state, not a constant, or value cannot be changed"
        );
        assert!(
            html.contains("id=\"valueBar\""),
            "the colour tab needs a value control"
        );
        assert!(
            html.contains("let colourVal"),
            "colourVal must be declared as mutable state"
        );
    }

    /// A preset may only show a selection ring when the live colour is that
    /// preset. The old code added the ring on click and never removed it, so a
    /// swatch stayed ringed while the wheel had moved somewhere else.
    #[test]
    fn a_preset_is_only_selected_when_the_colour_matches_it() {
        let html = include_str!("popover.html");

        assert!(
            html.contains("presetMatchesCurrent"),
            "the preset highlight must be decided by a match test, not by the click"
        );
        assert!(
            !html.contains("sw.classList.add('active')"),
            "clicking a preset must not force the ring on; the colour decides"
        );
        // Every path that changes the colour has to re-evaluate the highlight,
        // or the ring goes stale the moment the wheel moves.
        assert!(
            html.matches("refreshPresetHighlight()").count() >= 4,
            "each colour-changing path must call refreshPresetHighlight"
        );
    }

    /// Saturation is the wheel's radius, so there is exactly one bar and it
    /// controls brightness. A second saturation bar would be a duplicate
    /// control for the same channel.
    #[test]
    fn the_colour_tab_has_one_bar_and_it_is_brightness() {
        let html = include_str!("popover.html");

        assert!(
            !html.contains("id=\"saturationBar\""),
            "saturation is the wheel radius; a separate saturation bar is redundant"
        );
        assert!(
            html.contains("id=\"valueBar\""),
            "the single bar controls brightness (value)"
        );
    }

    /// The tab bar belongs above the panes, not below them.
    #[test]
    fn the_tab_bar_sits_above_the_content() {
        let html = include_str!("popover.html");
        let tabs = html
            .find("<nav class=\"tabs-bar\">")
            .expect("tab bar exists");
        let content = html
            .find("<main class=\"content\">")
            .expect("content area exists");

        assert!(
            tabs < content,
            "the tab bar must come before the content panes in the document"
        );
    }

    /// Phase 2.1: no tab may scroll. The panel is one fixed size, and a tab
    /// that does not fit is compacted rather than given a scrollbar.
    ///
    /// This guards the specific regression that shipped: `.content` was set to
    /// `overflow: hidden` while `.tab-pane` kept `overflow-y: auto`, so the
    /// panes still scrolled and the fixed-height contract was only half true.
    /// The Settings modal, the device dropdown, the discovery list and the
    /// pairing screen are overlays with their own caps and are meant to scroll,
    /// so this checks the pane rule itself rather than banning the property.
    #[test]
    fn no_tab_pane_scrolls() {
        let html = include_str!("popover.html");
        // There is more than one `.tab-pane` rule (the base layout and the
        // visibility/overflow one), so every one of them has to be checked.
        let mut found = 0;
        for (start, _) in html.match_indices(".tab-pane {") {
            let rule = html[start..]
                .split_once('}')
                .expect("a .tab-pane rule is closed")
                .0;
            // Comments in these rules discuss the old `overflow-y: auto` in
            // prose, so strip them before looking at the declarations.
            let decls: String = {
                let mut out = String::new();
                let mut in_comment = false;
                let mut chars = rule.chars().peekable();
                while let Some(c) = chars.next() {
                    if !in_comment && c == '/' && chars.peek() == Some(&'*') {
                        chars.next();
                        in_comment = true;
                    } else if in_comment && c == '*' && chars.peek() == Some(&'/') {
                        chars.next();
                        in_comment = false;
                    } else if !in_comment {
                        out.push(c);
                    }
                }
                out
            };
            found += 1;
            assert!(
                !decls.contains("overflow-y: auto"),
                "a scrolling tab pane breaks the fixed-height contract: {decls:?}"
            );
        }
        assert!(found >= 2, "expected the .tab-pane rules, found {found}");
        assert!(
            html.contains("overflow: hidden;\n    box-sizing: border-box;"),
            "the tab pane must clip rather than scroll"
        );
    }

    /// Phase 2.1: the panel is a fixed size, and the page reports that constant
    /// rather than measuring itself. A measured height is what used to make the
    /// window resize per tab.
    #[test]
    fn the_panel_height_is_a_constant_not_a_measurement() {
        let html = include_str!("popover.html");

        assert!(
            html.contains("const PANEL_HEIGHT = 480"),
            "the panel height must be a constant"
        );
        assert!(
            !html.contains("document.body.scrollHeight"),
            "measuring the body reintroduces per-tab resizing"
        );
    }

    /// Phase 3.1: one accent, and the chrome uses no other hue.
    ///
    /// The accent was written out as an rgba() literal in five places at four
    /// different alphas, plus a green "on" track, so "selected" looked slightly
    /// different on every tab and the toggle introduced a second accent.
    #[test]
    fn the_chrome_uses_one_accent_token() {
        let html = include_str!("popover.html");

        assert!(
            html.contains("--accent: #e9a23b"),
            "the accent must be a single token"
        );
        // The temperature gauge's thumb stroke is the one legitimate literal:
        // it is the warm end of the gradient the gauge renders, which is
        // content, not chrome. Everything in the stylesheet must use a token.
        let css = html
            .split_once("<style>")
            .expect("popover.html has a style block")
            .1
            .split_once("</style>")
            .expect("the style block is closed")
            .0;
        assert!(
            !css.contains("rgba(245, 158, 11"),
            "the amber must not be written as a literal in CSS; use --accent / --accent-tint"
        );
        // Green is a connection status, not an "on" state.
        assert!(
            !html.contains(".switch input:checked + .switch-slider {\n    background-color: var(--status-online)"),
            "an ON toggle must use the accent track, not the online status colour"
        );
    }

    /// Remove `<!-- ... -->` spans so a test can assert on rendered text
    /// without tripping over the comments that explain it.
    fn strip_html_comments(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(open) = rest.find("<!--") {
            out.push_str(&rest[..open]);
            match rest[open..].find("-->") {
                Some(close) => rest = &rest[open + close + 3..],
                None => return out,
            }
        }
        out.push_str(rest);
        out
    }

    /// #06: the Local Key help window is a licence-agreement shape.
    ///
    /// Fixed size and internally scrollable is the whole requirement. If the
    /// card ever sizes to its content the panel grows to ~900px and the
    /// popover, which is a fixed 480px NSPanel, clips it with no way to reach
    /// the bottom.
    #[test]
    fn the_local_key_help_window_is_fixed_size_and_scrolls_inside() {
        let html = include_str!("popover.html");

        // The card must declare a fixed height, not a max-height or auto.
        let card = html
            .split_once(".help-card {")
            .expect(".help-card rule exists")
            .1
            .split_once('}')
            .expect("the rule is closed")
            .0;
        assert!(
            card.contains("height: 372px"),
            "the help card must be a fixed height so the panel cannot grow"
        );
        assert!(
            !card.contains("max-height"),
            "a max-height would let the card shrink and the scroll region collapse"
        );

        // The scroll region must be the body, with the flex rules that let a
        // flex child actually scroll instead of expanding its parent.
        let body = html
            .split_once(".help-body {")
            .expect(".help-body rule exists")
            .1
            .split_once('}')
            .expect("the rule is closed")
            .0;
        assert!(
            body.contains("overflow-y: auto"),
            "the help body must scroll internally"
        );
        assert!(
            body.contains("min-height: 0"),
            "without min-height:0 a flex child cannot shrink below its content"
        );

        // Reachable from every key field, or the link is decoration.
        // pairResetKeyHelpLink removed: Path B is now informational only, no key input.
        for id in ["pairKeyHelpLink", "settingsKeyHelpLink"] {
            assert!(
                html.contains(&format!("id=\"{id}\"")),
                "the help link {id} must exist"
            );
        }
    }

    /// #07: the power-cycle instructions must not appear on Path A.
    ///
    /// A beginner who lands on power-cycle steps for a bulb that is already on
    /// the network factory-resets it and burns the saved local key. The two
    /// paths are separate DOM subtrees precisely so this is checkable: the
    /// Path A subtree must contain no reset language at all.
    #[test]
    fn path_a_never_shows_power_cycle_instructions() {
        let html = include_str!("popover.html");

        let path_a_raw = html
            .split_once("id=\"pairPathAFound\"")
            .expect("Path A exists")
            .1
            .split_once("id=\"pairPathBReset\"")
            .expect("Path B follows Path A")
            .0;

        // Strip HTML comments first. The source comments in this block explain
        // *why* there is no reset language here, and a naive substring check
        // matches its own explanation -- which is exactly what happened on the
        // first run of this test.
        let path_a = strip_html_comments(path_a_raw);

        for forbidden in ["power-cycl", "Power-cycl", "wall switch", "blink"] {
            assert!(
                !path_a.contains(forbidden),
                "Path A must not mention {forbidden:?}: a found bulb is already provisioned"
            );
        }
        // And it must say the thing that path is actually for.
        assert!(
            path_a.contains("already connected to your Wi-Fi"),
            "Path A must explain that the bulb is already on the network"
        );
    }

    /// #07: Path B is informational only — Tuya-only, no brand selector, no auto-advance.
    #[test]
    fn path_b_is_tuya_only_informational() {
        let html = include_str!("popover.html");

        let path_b = html
            .split_once("id=\"pairPathBReset\"")
            .expect("Path B exists")
            .1
            .split_once("id=\"pairStatus\"")
            .expect("Path B ends before the status line")
            .0;

        // Warns that only Tuya works; other brands not supported
        assert!(
            path_b.contains("Only Tuya based devices work here"),
            "Path B must state only Tuya devices work"
        );
        assert!(
            path_b.contains("other brands not supported as of now"),
            "Path B must say other brands not supported"
        );

        // Warns about factory-reset risk for already-paired bulbs
        assert!(
            path_b.contains("factory-resets"),
            "Path B must warn that power-cycling resets the bulb"
        );
        assert!(
            path_b.contains("saved key in Lumen will stop working"),
            "the warning must say the saved key stops working"
        );

        // No brand selector, no auto-advance target, no key input on Path B
        assert!(
            !path_b.contains("id=\"pairBrandSelect\""),
            "Path B must not have brand selector"
        );
        assert!(
            !path_b.contains("id=\"pairBulbFound\""),
            "Path B must not have auto-advance target"
        );
        assert!(
            !path_b.contains("id=\"pairResetKeyInput\""),
            "Path B must not have key input — use Path A after provisioning"
        );
        assert!(
            !path_b.contains("id=\"pairResetSaveBtn\""),
            "Path B must not have save button"
        );

        // Has the power-cycle timing info (2s/2s, 3-5 cycles, fast blink)
        assert!(
            path_b.contains("2 s") && path_b.contains("3 to 5"),
            "Path B must include the power-cycle timing"
        );
        assert!(
            path_b.contains("fast blink"),
            "Path B must mention the fast blink indicator"
        );

        // Points user to Path A after provisioning via brand app
        assert!(
            path_b.contains("Bulb already on my Wi-Fi"),
            "Path B must direct user to Path A"
        );
    }

    /// Phase 3.3: section labels are one type role, not six near-copies.
    #[test]
    fn section_labels_share_one_type_role() {
        let html = include_str!("popover.html");

        for sel in [
            ".temp-label",
            ".slider-title",
            ".sat-value-label",
            ".swatches h4",
            ".slider-header",
            ".countdown-label",
        ] {
            let rule = html
                .split_once(&format!("{sel} {{"))
                .unwrap_or_else(|| panic!("{sel} rule is missing"))
                .1
                .split_once('}')
                .expect("rule is closed")
                .0;
            assert!(
                rule.contains("font-size: var(--type-section)"),
                "{sel} must use the shared section-label size"
            );
            assert!(
                rule.contains("letter-spacing: var(--type-section-track)"),
                "{sel} must use the shared tracking"
            );
        }
    }

    /// Phase 3.3: Rhythm, Music and Timer render the same feature header, so
    /// the three tabs cannot drift apart again.
    #[test]
    fn the_feature_header_is_one_component() {
        let html = include_str!("popover.html");

        assert_eq!(
            html.matches("class=\"feature-header\"").count(),
            3,
            "Rhythm, Music and Timer must each use the shared feature header"
        );
        assert!(
            !html.contains("music-title-wrap") && !html.contains("schedule-title-wrap"),
            "the per-tab header copies must be gone"
        );
        assert!(
            html.contains("--type-feature: 15px") && html.contains("--type-subtitle: 12px"),
            "the feature header is 15px over a 12px subtitle"
        );
    }

    /// Phase 3.2: three button styles off one geometry, so the hierarchy is
    /// fill and border rather than a one-off glow.
    #[test]
    fn the_button_styles_share_one_geometry() {
        let html = include_str!("popover.html");

        for class in ["btn-primary", "btn-secondary", "btn-tertiary"] {
            assert!(
                html.contains(&format!(".{class} {{")),
                "the {class} style must exist"
            );
        }
        let base = html
            .split_once("  .btn {")
            .expect("the .btn base rule exists")
            .1
            .split_once('}')
            .expect("rule is closed")
            .0;
        assert!(
            base.contains("height: var(--control-h)"),
            "every button style shares one height"
        );
        assert!(
            base.contains("border-radius: var(--control-radius)"),
            "every button style shares one radius"
        );
    }

    /// Every theme must be a complete palette. A theme that sets the surface
    /// but not the ink renders unreadable text, which is what happened when the
    /// accent tokens lived only in `:root` and no theme could override them.
    #[test]
    fn every_theme_defines_a_complete_palette() {
        let html = include_str!("popover.html");

        for name in ["midnight", "graphite", "nordic", "dracula", "daylight"] {
            let start = html
                .find(&format!("html[data-theme=\"{name}\"] {{"))
                .unwrap_or_else(|| panic!("theme {name} is missing"));
            let block = &html[start..];
            let block = &block[..block.find('}').expect("theme block is closed")];
            for token in [
                "--ink-rgb",
                "--bg-surface",
                "--text-primary",
                "--text-secondary",
                "--accent:",
                "--accent-tint",
                "--accent-ring",
            ] {
                assert!(block.contains(token), "theme {name} must define {token}");
            }
        }
    }

    /// The theme selectors must be scoped to `html`. Unscoped attribute
    /// selectors also matched the Settings swatch buttons, so each swatch
    /// applied its own palette to itself and the Daylight label rendered
    /// dark-on-dark inside the Midnight panel.
    #[test]
    fn theme_selectors_are_scoped_to_the_root() {
        let html = include_str!("popover.html");

        for name in ["midnight", "graphite", "nordic", "dracula", "daylight"] {
            assert!(
                html.contains(&format!("html[data-theme=\"{name}\"] {{")),
                "theme {name} must be scoped to html"
            );
            // A bare selector would re-introduce the swatch bug.
            assert!(
                !html.contains(&format!("\n  [data-theme=\"{name}\"] {{")),
                "theme {name} must not use an unscoped attribute selector"
            );
        }
    }

    /// Every value interpolated into `innerHTML` must go through `escapeHtml`.
    ///
    /// The popover renders device ids, IPs and names that arrive from
    /// unauthenticated LAN broadcasts, plus saved-preset names from a
    /// user-editable config. One unescaped interpolation is a script injection
    /// into a page that can drive the light and read the paired key.
    ///
    /// This is a static check over the source, not a runtime one: it rejects
    /// any `+ <identifier>` concatenated into an `innerHTML` assignment unless
    /// the identifier is wrapped in `escapeHtml(...)`. It is deliberately blunt
    /// — a false positive costs one `escapeHtml` call.
    #[test]
    fn no_innerhtml_interpolation_skips_escape_html() {
        let html = include_str!("popover.html");

        // Walk each `innerHTML = ...;` statement and collect the interpolated
        // identifiers on the right-hand side.
        let mut offenders: Vec<String> = Vec::new();
        let mut rest = html;
        while let Some(pos) = rest.find("innerHTML") {
            let tail = &rest[pos..];
            // The statement ends at the first semicolon.
            let end = tail.find(';').unwrap_or(tail.len().min(400));
            let stmt = &tail[..end];
            // Only the right-hand side matters.
            if let Some(eq) = stmt.find('=') {
                let rhs = &stmt[eq + 1..];
                for piece in rhs.split('+') {
                    let piece = piece.trim();
                    // A bare identifier or member expression, not a literal and
                    // not already escaped.
                    let is_literal = piece.starts_with('\'') || piece.starts_with('"');
                    let escaped = piece.contains("escapeHtml(");
                    let is_call = piece.contains('(');
                    let looks_like_value = piece
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
                    if looks_like_value && !is_literal && !escaped && !is_call {
                        offenders.push(piece.to_string());
                    }
                }
            }
            rest = &rest[pos + "innerHTML".len()..];
        }

        assert!(
            offenders.is_empty(),
            "these values are interpolated into innerHTML without escapeHtml: {offenders:?}"
        );
    }

    /// The hex readout is editable, and typing into it has to drive the same
    /// HSV state the wheel does. A read-only span was the old behaviour.
    #[test]
    fn the_hex_readout_is_editable_and_drives_the_picker() {
        let html = include_str!("popover.html");

        assert!(
            html.contains("id=\"hexReadout\" class=\"hex-readout\" type=\"text\""),
            "the hex readout must be a text input"
        );
        assert!(
            html.contains("function parseHex(") && html.contains("function rgbToHsv("),
            "a typed hex needs a parser and an HSV conversion"
        );
        assert!(
            html.contains("function applyHexInput("),
            "typing a hex must write the shared colour state"
        );
        // The readout is an input now; writing textContent would do nothing.
        assert!(
            !html.contains("hexReadout.textContent"),
            "the hex field is an input, so it must be written with .value"
        );
    }

    /// A state poll must not overwrite the field while the user is typing in it.
    #[test]
    fn the_hex_field_is_not_clobbered_while_focused() {
        let html = include_str!("popover.html");

        assert!(
            html.contains("document.activeElement !== hexReadout"),
            "a repaint must skip the hex field while it has focus"
        );
    }

    /// The app opens on the Colour tab, and the tab's position is unchanged.
    #[test]
    fn the_app_opens_on_the_colour_tab() {
        let html = include_str!("popover.html");

        assert!(
            html.contains("showTab('colour');"),
            "the app must open on the Colour tab"
        );
        assert!(
            !html.contains("showTab('white');"),
            "the initial tab must not be White"
        );
        // Position in the bar is untouched: White is still first, Colour second.
        let white = html.find("data-tab=\"white\"").expect("white tab exists");
        let colour = html.find("data-tab=\"colour\"").expect("colour tab exists");
        assert!(white < colour, "Colour must stay second, right after White");
    }

    /// The picker opens on #000F2E at Sat 100% / Bri 18%.
    ///
    /// #000F2E is rgb(0, 15, 46): value 18% (46/255), saturation 100% (min 0),
    /// hue 220. The page and the Rust default have to agree, or the first
    /// snapshot overwrites the page with a different colour.
    #[test]
    fn the_default_colour_is_the_navy() {
        let html = include_str!("popover.html");

        assert!(html.contains("const DEFAULT_HUE = 220;"), "hue 220");
        assert!(html.contains("const DEFAULT_SAT = 100;"), "sat 100%");
        assert!(html.contains("const DEFAULT_VAL = 18;"), "bri 18%");
        assert!(
            html.contains("mode: 'colour'"),
            "the default mode must be colour, not white"
        );
    }

    /// The theme control lives in the header, not in Settings. A Settings
    /// section cost a block of panel height (and a scroll) for a preference
    /// that is set once.
    #[test]
    fn the_theme_control_is_in_the_header_not_settings() {
        let html = include_str!("popover.html");

        assert!(
            html.contains("id=\"themeCycle\""),
            "the header needs a cycle control"
        );
        assert!(
            html.contains("id=\"themeMenu\""),
            "the header needs a picker menu"
        );
        // The old Settings grid must be gone.
        assert!(
            !html.contains("id=\"themeGrid\""),
            "the Settings theme grid must be removed"
        );
        assert!(
            !html.contains("theme-swatch"),
            "the Settings swatch grid must be removed"
        );
    }

    /// The theme menu must clear the tab bar, or the tab row is unreadable
    /// while it is open.
    #[test]
    fn the_theme_menu_clears_the_tab_bar() {
        let html = include_str!("popover.html");

        assert!(
            html.contains("top: calc(var(--header-h) + var(--tabbar-h) + 4px);"),
            "the menu must be positioned below the header and tab bar"
        );
    }

    /// The hex field must not look active until the user interacts with it.
    ///
    /// WKWebView makes the first focusable element first responder when the
    /// panel becomes key, and in the Colour tab that is the hex input -- so it
    /// opened with its accent ring showing, as if it had been clicked.
    #[test]
    fn the_hex_field_does_not_look_active_on_launch() {
        let html = include_str!("popover.html");

        assert!(
            !html.contains(".hex-readout:focus {"),
            "a bare :focus paints the accent ring on initial focus"
        );
        assert!(
            html.contains(".hex-readout.editing"),
            "the active look must be driven by an explicit editing class"
        );
        assert!(
            html.contains("classList.add('editing')"),
            "a real interaction must set the editing class"
        );
        assert!(
            html.contains("classList.remove('editing')"),
            "blur must clear the editing class"
        );
    }

    /// Controls are gated when the light is unreachable, but Settings is not.
    ///
    /// Dragging the wheel while the light was offline looked like it worked and
    /// silently did nothing. The controls now say so; Settings stays usable
    /// because re-pairing and rescanning are what you need in that state.
    #[test]
    fn offline_locks_the_controls_but_not_settings() {
        let html = include_str!("popover.html");

        assert!(
            html.contains(".tab-pane.offline-locked"),
            "there must be an offline lock state"
        );
        assert!(
            html.contains("pointer-events: none"),
            "locked controls must not accept input"
        );
        assert!(
            html.contains("function applyOfflineLock("),
            "the lock must be applied from the connection status"
        );
        assert!(
            html.contains("function isReachable("),
            "reachability must be one predicate, not scattered checks"
        );
        // Settings is outside the panes, so the lock cannot reach it -- assert
        // the selector list does not include it.
        let lock_start = html
            .find(".tab-pane.offline-locked")
            .expect("lock rules exist");
        let lock_block = &html[lock_start..lock_start + 900];
        assert!(
            !lock_block.contains("settings"),
            "the offline lock must not disable Settings"
        );
    }

    /// A build-time override keeps the controls usable without a light.
    #[test]
    fn ui_dev_unlocks_the_controls_for_development() {
        let html = include_str!("popover.html");

        assert!(
            html.contains("function uiDev()"),
            "the dev flag must be readable"
        );
        assert!(
            html.contains("LUMEN_UI_DEV"),
            "the dev flag must be documented by name"
        );
        assert!(
            html.contains("!isReachable() && !uiDev()"),
            "the dev flag must bypass the lock"
        );
    }

    /// The toggles in the feature headers must lock too. They send commands
    /// like any slider, and leaving them live is what let Rhythm and Music be
    /// switched on while the light was unreachable.
    #[test]
    fn offline_locks_the_feature_header_toggles() {
        let html = include_str!("popover.html");

        assert!(
            html.contains(".tab-pane.offline-locked .feature-header .switch-container"),
            "the Audio Reactive and Circadian toggles must be covered by the lock"
        );
    }

    /// The lock must be applied at startup, not only when a status event
    /// arrives. Between launch and the first poll result every control used to
    /// be live, which is the window where commands went into a dead socket.
    #[test]
    fn the_controls_start_locked() {
        let html = include_str!("popover.html");

        // The startup call is the LAST one in the file: the other lives inside
        // renderConnectionStatus, which runs later at event time.
        let call = html
            .rfind("applyOfflineLock();")
            .expect("the lock is applied at startup");
        // It must come after `tabItems` is declared: placed earlier it threw
        // "Cannot access 'tabItems' before initialization" and did nothing.
        let tab_items = html
            .find("const tabItems = document.querySelectorAll")
            .expect("tabItems is declared");
        assert!(
            call > tab_items,
            "applyOfflineLock must run after tabItems exists, or it throws"
        );
    }

    /// Only the offline message turns red; the shortcut key chip keeps its
    /// normal styling, because a red keycap reads as "the shortcut is broken".
    #[test]
    fn the_offline_footer_does_not_redden_the_key_chip() {
        let html = include_str!("popover.html");

        let start = html
            .find(".hotkey-hint.offline {")
            .expect("the offline footer style exists");
        let block = &html[start..start + 400];
        assert!(
            !block.contains(".hotkey-keys"),
            "the offline style must not restyle the key chip: {block}"
        );
    }

    /// A stray copy of a function body pasted at top level leaves an orphaned
    /// `}` and kills the whole script block, which silently disables every tab.
    /// The parser cannot catch it from Rust, but the shape is recognisable: a
    /// closing brace indented as if it were inside a function, directly after
    /// another function's closing brace.
    #[test]
    fn the_script_block_has_no_orphaned_brace() {
        let html = include_str!("popover.html");
        let script = html
            .split_once("<script>")
            .expect("popover.html has a script block")
            .1
            .split_once("</script>")
            .expect("the script block is closed")
            .0;

        let mut depth: i32 = 0;
        for (i, line) in script.lines().enumerate() {
            let opens = line.matches('{').count() as i32;
            let closes = line.matches('}').count() as i32;
            depth += opens - closes;
            assert!(
                depth >= 0,
                "script line {} closes a block that was never opened, which is a \
                 syntax error and disables every tab: {:?}",
                i + 1,
                line.trim()
            );
        }
        assert_eq!(depth, 0, "the script block has unbalanced braces");
    }
}
