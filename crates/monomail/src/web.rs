//! An HTML message in a `WKWebView`: scripts off, no website data kept, no
//! navigation inside it. A link opens in the browser. The HTML arrives
//! sanitized, with remote content already held back unless it was asked
//! for, and a Content-Security-Policy says the same again.

use crate::native_view::Host;
use gpui::{Bounds, Pixels, Window};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSImage, NSWorkspace};
use objc2_foundation::{NSError, NSObject, NSObjectProtocol, NSRect, NSString};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKNavigationType, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore,
};

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Guard` doesn't
    // implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "MonomailMessageNavigationGuard"]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct Guard;

    unsafe impl NSObjectProtocol for Guard {}

    unsafe impl WKNavigationDelegate for Guard {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        unsafe fn decide(
            &self,
            _: &WKWebView,
            action: &WKNavigationAction,
            reply: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // SAFETY: the action is valid during this call.
            let (kind, url) = unsafe { (action.navigationType(), action.request().URL()) };
            if kind == WKNavigationType::LinkActivated {
                if let Some(url) = url {
                    let scheme = url.scheme().map(|s| s.to_string()).unwrap_or_default();
                    if matches!(scheme.as_str(), "http" | "https" | "mailto") {
                        NSWorkspace::sharedWorkspace().openURL(&url);
                    }
                }
                reply.call((WKNavigationActionPolicy::Cancel,));
                return;
            }
            // Only the page this view loads itself, which has no URL of its own.
            let own = url
                .and_then(|u| u.absoluteString())
                .is_some_and(|u| u.to_string() == "about:blank");
            reply.call((if own {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            },));
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn failed(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            eprintln!(
                "monomail: a message didn't load: {}",
                error.localizedDescription()
            );
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed_early(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            eprintln!(
                "monomail: a message didn't load: {}",
                error.localizedDescription()
            );
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn crashed(&self, _: &WKWebView) {
            eprintln!("monomail: the web view's content process ended");
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, web: &WKWebView, _: Option<&WKNavigation>) {
            if std::env::var_os("MONOMAIL_DEBUG_WEB").is_some() {
                eprintln!("monomail: a message finished loading");
            }
            if let Some(dir) = std::env::var_os("MONOMAIL_WEB_SNAPSHOTS") {
                snapshot(web, std::path::PathBuf::from(dir));
            }
        }
    }
);

/// Saves what WebKit itself drew, as TIFF, for telling a page that never
/// paints from a screen capture that can't see it. Only for checking the
/// app, when `MONOMAIL_WEB_SNAPSHOTS` names a folder.
fn snapshot(web: &WKWebView, dir: std::path::PathBuf) {
    static TAKEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = TAKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let done = block2::RcBlock::new(move |image: *mut NSImage, _: *mut NSError| {
        // SAFETY: WebKit passes a valid image or null.
        let Some(image) = (unsafe { image.as_ref() }) else {
            eprintln!("monomail: WebKit gave no snapshot");
            return;
        };
        if let Some(data) = image.TIFFRepresentation() {
            let _ = std::fs::write(dir.join(format!("web-{n}.tiff")), data.to_vec());
        }
    });
    // SAFETY: on the main thread, with a block that outlives the call.
    unsafe { web.takeSnapshotWithConfiguration_completionHandler(None, &done) };
}

pub struct Page {
    host: Host<WKWebView>,
    _guard: Retained<Guard>,
    shown: Option<String>,
}

/// The page around a message's HTML: its own colors where it sets none,
/// and nothing loaded from anywhere unless the HTML already allows it.
fn page(html: &str) -> String {
    let remote = if html.contains("src=\"http") || html.contains("url(http") {
        " https:"
    } else {
        ""
    };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:{remote}; style-src 'unsafe-inline'{remote}; font-src data:{remote}\">\
         <meta name=\"color-scheme\" content=\"light\">\
         <style>html{{background:#fff}}body{{margin:16px;font:14px -apple-system,system-ui,sans-serif;color:#1d1d1f;word-wrap:break-word}}img{{max-width:100%;height:auto}}blockquote{{margin:0 0 0 .5em;padding-left:1em;border-left:2px solid #ccc;color:#555}}</style>\
         </head><body>{html}</body></html>"
    )
}

impl Page {
    /// `None` off the main thread or without an AppKit window.
    pub fn new(window: &Window) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let guard = Guard::alloc(mtm).set_ivars(());
        // SAFETY: NSObject's designated initializer.
        let guard: Retained<Guard> = unsafe { msg_send![super(guard), init] };
        // SAFETY: on the main thread.
        unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            let preferences = config.preferences();
            preferences.setJavaScriptCanOpenWindowsAutomatically(false);
            #[allow(deprecated)]
            preferences.setJavaScriptEnabled(false);
            config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
            let web = WKWebView::initWithFrame_configuration(
                WKWebView::alloc(mtm),
                NSRect::ZERO,
                &config,
            );
            web.setNavigationDelegate(Some(ProtocolObject::from_ref(&*guard)));
            Some(Self {
                host: Host::new(web, true, window)?,
                _guard: guard,
                shown: None,
            })
        }
    }

    /// Loads `html`, unless it's what the view already shows.
    pub fn show(&mut self, html: &str) {
        if self.shown.as_deref() == Some(html) {
            return;
        }
        self.shown = Some(html.to_string());
        // SAFETY: on the main thread, as the element paints.
        unsafe {
            self.host
                .view
                .loadHTMLString_baseURL(&NSString::from_str(&page(html)), None);
        }
    }

    pub fn place(&self, bounds: Bounds<Pixels>, window: &Window) {
        self.host.place(bounds, window);
    }
}
