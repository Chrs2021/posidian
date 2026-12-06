//! HTML mail, shown by WebKitGTK (the engine of the Web tile, titan-webkit). Mail is someone
//! else's page, so the view is shut tight:
//! - no scripts at all (JavaScript off, markup's included), no plugins, media, WebGL, storage;
//!   an ephemeral network session (no cookies, no cache kept);
//! - nothing from the network unless asked: a Content-Security-Policy put first in the document
//!   lets images come only from the message itself (`cid:`, served from its parts by a URI
//!   scheme of this view's own) and `data:`. "Load images" (shown when the mail has remote ones)
//!   shows it again with http(s) images and styles allowed: remote images tell the sender when
//!   and where the mail was read (tracking pixels), so it's per message, never by default;
//! - no navigation: a tapped link opens in the Web app (titan-webkit), mailto: in Mail's Write
//!   page; anything else is ignored.
//! On a white page (mail is made for one), images and wide tables kept within its width.

use gtk::{gdk, gio, glib, prelude::*};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use webkit6::prelude::*;

/// (MIME type, bytes) by Content-ID
type Parts = Rc<RefCell<HashMap<String, (String, Vec<u8>)>>>;

pub struct HtmlView {
    pub view: webkit6::WebView,
    parts: Parts,
}

/// the policy: the message's own parts only, or with the network's images and styles
pub fn policy(remote: bool) -> &'static str {
    if remote {
        "default-src 'none'; img-src cid: data: https: http:; style-src 'unsafe-inline' https: http:; font-src data: https:"
    } else {
        "default-src 'none'; img-src cid: data:; style-src 'unsafe-inline'; font-src data:"
    }
}

/// The document shown: the policy and the page's fitting first (a meta before `<html>` goes into
/// the head; more policies from the mail can only narrow it), then the mail as it is
pub fn document(html: &str, remote: bool) -> String {
    format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"referrer\" content=\"no-referrer\">\
         <style>html{{background:#fff}}body{{margin:10px;overflow-wrap:anywhere}}\
         img{{max-width:100%;height:auto}}table{{max-width:100%}}pre{{white-space:pre-wrap}}</style>{html}",
        policy(remote)
    )
}

/// whether the mail asks for anything from the network (images, styles, backgrounds)
pub fn has_remote(html: &str) -> bool {
    let l = html.to_ascii_lowercase();
    ["src=\"http", "src='http", "src=http", "background=\"http", "url(http", "url('http", "url(\"http", "href=\"http"]
        .iter()
        .any(|p| {
            // a link (<a href>) is no load; a stylesheet's is
            if *p == "href=\"http" { l.contains("<link") && l.contains(p) } else { l.contains(p) }
        })
}

/// where a tapped link goes
#[derive(Debug, PartialEq)]
pub enum Link {
    Web(String),
    Mail(String),
    Ignore,
}

pub fn link(uri: &str) -> Link {
    let l = uri.to_ascii_lowercase();
    if l.starts_with("https://") || l.starts_with("http://") {
        Link::Web(uri.to_string())
    } else if let Some(rest) = uri.get(7..).filter(|_| l.starts_with("mailto:")) {
        Link::Mail(rest.split('?').next().unwrap_or("").to_string())
    } else {
        Link::Ignore
    }
}

impl HtmlView {
    /// `on_mailto`: a tapped mailto: link's address; `on_web`: a link sent to the Web app (which
    /// takes a moment to come up)
    pub fn new(on_mailto: impl Fn(&str) + 'static, on_web: impl Fn() + 'static) -> HtmlView {
        let parts: Parts = Rc::new(RefCell::new(HashMap::new()));
        let ctx = webkit6::WebContext::new();
        let p = parts.clone();
        ctx.register_uri_scheme("cid", move |req| {
            let id = req.uri().map(|u| u.trim_start_matches("cid:").to_string()).unwrap_or_default();
            let id = glib::Uri::unescape_string(&id, None::<&str>).map(|s| s.to_string()).unwrap_or(id);
            match p.borrow().get(&id) {
                Some((mime, data)) => {
                    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(data));
                    req.finish(&stream, data.len() as i64, Some(mime));
                }
                None => {
                    let mut e = glib::Error::new(gio::IOErrorEnum::NotFound, "no such part");
                    req.finish_error(&mut e);
                }
            }
        });
        let settings = webkit6::Settings::new();
        settings.set_enable_javascript(false);
        settings.set_enable_javascript_markup(false);
        settings.set_javascript_can_open_windows_automatically(false);
        settings.set_javascript_can_access_clipboard(false);
        settings.set_enable_page_cache(false);
        settings.set_enable_webgl(false);
        settings.set_enable_media(false);
        settings.set_enable_media_stream(false);
        settings.set_enable_mediasource(false);
        settings.set_enable_encrypted_media(false);
        settings.set_enable_webaudio(false);
        settings.set_enable_fullscreen(false);
        settings.set_enable_dns_prefetching(false);
        settings.set_enable_developer_extras(false);
        settings.set_allow_file_access_from_file_urls(false);
        settings.set_auto_load_images(true);
        settings.set_default_font_size(16);
        settings.set_minimum_font_size(12);
        let session = webkit6::NetworkSession::new_ephemeral();
        let view = webkit6::WebView::builder().web_context(&ctx).network_session(&session).settings(&settings).build();
        view.set_background_color(&gdk::RGBA::WHITE);
        view.set_vexpand(true);
        view.set_hexpand(true);
        view.connect_decide_policy(move |_, decision, kind| {
            match kind {
                webkit6::PolicyDecisionType::NavigationAction | webkit6::PolicyDecisionType::NewWindowAction => {
                    let Some(nav) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>() else {
                        decision.ignore();
                        return true;
                    };
                    let Some(mut action) = nav.navigation_action() else {
                        decision.ignore();
                        return true;
                    };
                    let uri = action.request().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_default();
                    // the message itself (load_html's about:blank)
                    if uri == "about:blank" && action.navigation_type() == webkit6::NavigationType::Other {
                        decision.use_();
                        return true;
                    }
                    decision.ignore();
                    if action.is_user_gesture() || action.navigation_type() == webkit6::NavigationType::LinkClicked {
                        match link(&uri) {
                            Link::Web(u) => {
                                open_web(&u);
                                on_web();
                            }
                            Link::Mail(a) => on_mailto(&a),
                            Link::Ignore => {}
                        }
                    }
                    true
                }
                _ => {
                    decision.use_();
                    true
                }
            }
        });
        view.connect_web_process_terminated(|_, reason| eprintln!("titan-mail: the HTML view's page process ended: {reason:?}"));
        view.connect_load_failed(|_, _, uri, e| {
            eprintln!("titan-mail: HTML view: {uri}: {e}");
            false
        });
        HtmlView { view, parts }
    }

    /// show a message's HTML with its inline parts
    pub fn show(&self, html: &str, inline: &[(String, String, Vec<u8>)], remote: bool) {
        {
            let mut p = self.parts.borrow_mut();
            p.clear();
            for (id, mime, data) in inline {
                p.insert(id.clone(), (mime.clone(), data.clone()));
            }
        }
        self.view.load_html(&document(html, remote), Some("about:blank"));
    }

    pub fn clear(&self) {
        self.parts.borrow_mut().clear();
        self.view.load_html("", Some("about:blank"));
    }
}

/// a link in the Web app (Home's Web tile)
fn open_web(url: &str) {
    let app = std::env::var("TITAN_WEB_APP").unwrap_or_else(|_| "/usr/local/bin/titan-webkit".into());
    if let Err(e) = std::process::Command::new(&app).arg(url).spawn() {
        eprintln!("titan-mail: {app}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_comes_first() {
        let d = document("<html><head><title>t</title></head><body>x</body></html>", false);
        assert!(d.starts_with("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src cid: data:;"));
        assert!(!d.contains("https:"));
        assert!(document("x", true).contains("img-src cid: data: https: http:"));
    }

    #[test]
    fn remote_content_spotted() {
        assert!(has_remote("<img src=\"https://t.example/p.gif\">"));
        assert!(has_remote("<td style=\"background:url(https://x/y.png)\">"));
        assert!(has_remote("<LINK rel=stylesheet HREF=\"http://x/s.css\">"));
        assert!(!has_remote("<a href=\"https://example.com\">a link</a><img src=\"cid:a\">"));
    }

    #[test]
    fn links() {
        assert_eq!(link("https://example.com/a?b"), Link::Web("https://example.com/a?b".into()));
        assert_eq!(link("MAILTO:a@b.c?subject=hi"), Link::Mail("a@b.c".into()));
        assert_eq!(link("javascript:alert(1)"), Link::Ignore);
        assert_eq!(link("file:///etc/passwd"), Link::Ignore);
    }
}
