//! Fixes for WebKit, AppKit and tao behaviour on the Mac.

use std::ffi::c_char;
use std::sync::OnceLock;

use objc2::ffi::class_addMethod;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Imp, Sel};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply, NSWindow};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSUserDefaults, ns_string};
use objc2_web_kit::{WKWebView, WKWebViewConfiguration};
use tauri::webview::PlatformWebview;
use tauri::{AppHandle, WebviewWindow};

/// Sets this app's fallback defaults. It writes nothing to disk, and anything the writer picks from
/// the editor's own context menu wins.
///
/// - Spellcheck: WKWebView leaves "Check Spelling While Typing" off until someone turns it on.
/// - Smart lists: WebKit turns "- " into an HTML list. Markdown needs the hyphen.
///
/// Smart quotes, dashes and autocorrect are left alone, so they follow System Settings.
pub fn register_defaults() {
    let keys = [
        ns_string!("WebContinuousSpellCheckingEnabled"),
        ns_string!("WebSmartListsEnabled"),
    ];
    let (yes, no) = (NSNumber::new_bool(true), NSNumber::new_bool(false));
    let values: [&AnyObject; 2] = [&yes, &no];
    let defaults = NSDictionary::<NSString, AnyObject>::from_slices(&keys, &values);
    // SAFETY: both values are property-list types, as `registerDefaults:` requires.
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
}

/// The app's WKWebView. Main thread only.
pub fn web_view(webview: &PlatformWebview) -> Retained<WKWebView> {
    // SAFETY: on macOS `inner` is the live WKWebView that `webview` was made for.
    unsafe { Retained::retain(webview.inner().cast::<WKWebView>()) }.expect("no web view")
}

/// Settings for the web view that let its page draw at the display's full rate.
///
/// WebKit holds pages near 60 frames a second, even on a 120 Hz screen, so a letter can wait 16 ms
/// just for its turn to be drawn. The switch is private API, the same one as in Safari's Feature
/// Flags, and it only works if it's set before the web view exists. Set `PLINY_WEBKIT_60FPS=1` to
/// see WebKit's default.
pub fn full_frame_rate(mtm: MainThreadMarker) -> Retained<WKWebViewConfiguration> {
    // SAFETY: each private selector is checked before use, and the types are from WebKit's
    // WKPreferencesPrivate.h and _WKFeature.h.
    unsafe {
        let configuration = WKWebViewConfiguration::new(mtm);
        if std::env::var_os("PLINY_WEBKIT_60FPS").is_some() {
            return configuration;
        }
        let preferences = configuration.preferences();
        let class = preferences.class();
        let has_list: bool = msg_send![class, respondsToSelector: sel!(_features)];
        if has_list && class.responds_to(sel!(_setEnabled:forFeature:)) {
            let features: Retained<NSArray<AnyObject>> = msg_send![class, _features];
            for feature in &features {
                let key: Retained<NSString> = msg_send![&*feature, key];
                if key.to_string() == "PreferPageRenderingUpdatesNear60FPSEnabled" {
                    let _: () = msg_send![&*preferences, _setEnabled: false, forFeature: &*feature];
                    return configuration;
                }
            }
        }
        eprintln!("pliny: this WebKit has no 60 fps switch; drawing at its default rate");
        configuration
    }
}

/// Puts the "unsaved" dot in the window's close button.
pub fn set_document_edited(window: &WebviewWindow, edited: bool) {
    if let Ok(pointer) = window.ns_window() {
        // SAFETY: the pointer is this live window, and Tauri runs this command on the main thread.
        unsafe { &*pointer.cast::<NSWindow>() }.setDocumentEdited(edited);
    }
}

static APP: OnceLock<AppHandle> = OnceLock::new();

/// Makes the Dock's Quit, logging out and shutting down ask about unsaved changes.
///
/// They all call `terminate:`. tao's app delegate doesn't implement `applicationShouldTerminate:`,
/// so AppKit would end the process without asking. We add the method to its class.
pub fn ask_before_terminating(app: &AppHandle) {
    extern "C-unwind" fn should_terminate(
        _: &AnyObject,
        _: Sel,
        _: &NSApplication,
    ) -> NSApplicationTerminateReply {
        if APP.get().is_none_or(crate::request_close) {
            NSApplicationTerminateReply::TerminateNow
        } else {
            NSApplicationTerminateReply::TerminateCancel
        }
    }

    let _ = APP.set(app.clone());
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(delegate) = NSApplication::sharedApplication(mtm).delegate() else {
        return;
    };
    let delegate: &AnyObject = (*delegate).as_ref();
    let types: *const c_char = c"Q@:@".as_ptr();
    // SAFETY: the function matches the selector's signature and the type string. If tao ever adds
    // this method itself, `class_addMethod` returns NO and changes nothing.
    let added = unsafe {
        type Method =
            extern "C-unwind" fn(&AnyObject, Sel, &NSApplication) -> NSApplicationTerminateReply;
        let method = std::mem::transmute::<Method, Imp>(should_terminate);
        class_addMethod(
            std::ptr::from_ref(delegate.class()).cast_mut(),
            sel!(applicationShouldTerminate:),
            method,
            types,
        )
    };
    if added != Bool::YES {
        eprintln!("pliny: quitting from the Dock won't ask about unsaved changes");
    }
}
