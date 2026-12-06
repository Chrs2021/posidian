//! titan-ui: the Titan Pocket's app frame and water controls for GTK 4 apps in Rust, a port of
//! titan_ui4.py and titan_water4.py (docs/desktop.md, "The GTK 4 app frame" and "GTK 4 and GPU
//! water"). Both libraries read the same shared files from /usr/local/share/titan/ui (the
//! theme's CSS, the water's GLSL, the icons, the wallpapers' recipes), so Python and Rust apps
//! look alike pixel for pixel; userspace/titan-comp/pixdiff.py checks that.
//!
//! Ported so far: assets, theme, paint (wallpapers, icons, the `Wallpaper` widget), physics
//! (Spring, Membrane, fourier), water (the droplet shader, push_drop, backdrops), Droplet,
//! springy (Springy's ticker), text (cached Pango labels), glass (push_vial, GlassButton), frame (AppWindow, Header,
//! round_button, Choice, row, section, edge_top, scroll), slosh (the tilt; sensors: the
//! accelerometer), check (WaterCheck), slider (WaterSlider), radio (WaterRadio), nav (NavSlider),
//! scroll (WaterScrollBar, water_scroll). That's all of titan_ui4 and titan_water4's widgets; app
//! (titan_ui4.run: one copy at a time, on the big cores) starts an app.

pub mod app;
pub mod assets;
pub mod check;
pub mod droplet;
pub mod frame;
pub mod gl;
pub mod glass;
pub mod nav;
pub mod paint;
pub mod physics;
pub mod radio;
pub mod scroll;
pub mod sensors;
pub mod slider;
pub mod slosh;
pub mod springy;
pub mod text;
pub mod theme;
pub mod vibrator;
pub mod water;
