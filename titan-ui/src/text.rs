//! Text drawn by the water controls (titan_water4: FONT, INK, layout, text, text_size, fitted):
//! Pango layouts made with the widget's context and cached per widget, since a control redraws
//! its labels every frame it moves.

use gtk::{graphene, pango, prelude::*};
use std::{cell::RefCell, collections::HashMap};

use crate::water::rgba;

pub const FONT: &str = "Atkinson Hyperlegible";
/// dark text on lit water
pub const INK: &str = "#141821";

type Laid = (pango::Layout, (i32, i32));

/// a widget's layouts: (string, px, bold) and, cut with an ellipsis, (.., width)
#[derive(Default)]
pub struct Texts {
    layouts: RefCell<HashMap<(String, i32, bool), Laid>>,
    fitted: RefCell<HashMap<(String, i32, bool, i32), Laid>>,
}

impl Texts {
    /// the text's layout and its size in px
    pub fn layout<W: IsA<gtk::Widget>>(&self, widget: &W, string: &str, size: i32, bold: bool) -> Laid {
        let mut cache = self.layouts.borrow_mut();
        let key = (string.to_string(), size, bold);
        if let Some(l) = cache.get(&key) {
            return l.clone();
        }
        if cache.len() > 256 {
            cache.clear(); // changing values (a slider's) don't pile up
        }
        let fd = pango::FontDescription::from_string(&format!("{} {} {}px", FONT, if bold { "Bold" } else { "" }, size));
        let lay = widget.create_pango_layout(Some(string));
        lay.set_font_description(Some(&fd));
        let px = lay.pixel_size();
        cache.insert(key, (lay.clone(), px));
        (lay, px)
    }

    pub fn size<W: IsA<gtk::Widget>>(&self, widget: &W, string: &str, size: i32, bold: bool) -> (i32, i32) {
        self.layout(widget, string, size, bold).1
    }

    /// the text cut to width px with an ellipsis
    pub fn fitted<W: IsA<gtk::Widget>>(&self, widget: &W, string: &str, size: i32, bold: bool, width: f64) -> Laid {
        let key = (string.to_string(), size, bold, width as i32);
        if let Some(l) = self.fitted.borrow().get(&key) {
            return l.clone();
        }
        let lay = self.layout(widget, string, size, bold).0.copy();
        lay.set_width(width as i32 * pango::SCALE);
        lay.set_ellipsize(pango::EllipsizeMode::End);
        let px = lay.pixel_size();
        let mut cache = self.fitted.borrow_mut();
        if cache.len() > 32 {
            cache.clear();
        }
        cache.insert(key, (lay.clone(), px));
        (lay, px)
    }

    /// a line of text at (x, y) (its top), aligned 0 left .. 1 right of x (or within width); the
    /// board's text-shadow as a 1 px offset copy. Its size.
    #[allow(clippy::too_many_arguments)]
    pub fn text<W: IsA<gtk::Widget>>(
        &self,
        s: &gtk::Snapshot,
        widget: &W,
        x: f64,
        y: f64,
        string: &str,
        size: i32,
        bold: bool,
        color: &str,
        align: f64,
        alpha: f64,
        shadow: bool,
        width: Option<f64>,
    ) -> (i32, i32) {
        let (lay, (w, h)) = self.layout(widget, string, size, bold);
        let x = match width {
            Some(width) => x + (width - w as f64) * align,
            None => x - w as f64 * align,
        };
        if shadow {
            s.save();
            s.translate(&graphene::Point::new(x as f32, (y + 1.0) as f32));
            s.append_layout(&lay, &rgba("#000000", Some((0.35 * alpha) as f32)));
            s.restore();
        }
        s.save();
        s.translate(&graphene::Point::new(x as f32, y as f32));
        s.append_layout(&lay, &rgba(color, Some(alpha as f32)));
        s.restore();
        (w, h)
    }
}
