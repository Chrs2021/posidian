//! A container whose child is drawn by GTK's Cairo renderer into one texture, which the window's
//! own renderer then draws. The top bar is in one: on the phone under GTK 4.18 (Debian 13), its
//! GPU renderer drew rectangles of the status pill empty (the pill under them included) where
//! its glyphs and text changed, while GSK_RENDERER=cairo drew them right (2026-11-28; no GPU
//! optimization switch, GSK_GPU_DISABLE, helped). The renderer can't be chosen per window, so
//! the bar's widgets render through a Cairo renderer of their own here; layout and input stay
//! theirs. The bar is small (720 x 45), so a redraw on the CPU costs little.

use gtk::{glib, graphene, gsk, prelude::*, subclass::prelude::*};
use std::cell::RefCell;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct CairoBin {
        pub renderer: RefCell<Option<gsk::Renderer>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CairoBin {
        const NAME: &'static str = "TitanCairoBin";
        type Type = super::CairoBin;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for CairoBin {
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
            if let Some(r) = self.renderer.take() {
                r.unrealize();
            }
        }
    }

    impl WidgetImpl for CairoBin {
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let Some(child) = obj.first_child() else { return };
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let k = obj.scale_factor().max(1) as f32;
            // the child's drawing, at the screen's scale
            let inner = gtk::Snapshot::new();
            inner.scale(k, k);
            obj.snapshot_child(&child, &inner);
            let Some(node) = inner.to_node() else { return };
            let mut r = self.renderer.borrow_mut();
            if r.is_none() {
                let cairo: gsk::Renderer = gsk::CairoRenderer::new().upcast();
                if cairo.realize(None::<&gtk::gdk::Surface>).is_err() {
                    // no Cairo renderer: the child as it is
                    drop(r);
                    obj.snapshot_child(&child, s);
                    return;
                }
                *r = Some(cairo);
            }
            let tex = r.as_ref().unwrap().render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, w * k, h * k)));
            s.append_texture(&tex, &graphene::Rect::new(0.0, 0.0, w, h));
        }
    }
}

glib::wrapper! {
    pub struct CairoBin(ObjectSubclass<imp::CairoBin>) @extends gtk::Widget;
}

impl CairoBin {
    pub fn new(child: &impl IsA<gtk::Widget>) -> CairoBin {
        let b: CairoBin = glib::Object::new();
        child.set_parent(&b);
        b
    }
}
