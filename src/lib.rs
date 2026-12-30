//! NSH 0.12.0 platform backend for WeChat Mini Programs (`--target miniprogram`).
//!
//! Supports both Rust-root apps (`App::Rust`) and TSX apps (`App::Js` via
//! NSH's host-JS bridge `nsh_engine::browser`, feature `browser`).
//!
//! - `LocalEngine` runs layout, reactivity, and component state in WebAssembly
//!   inside the Mini Program's logic layer.
//! - Each committed `MountBatch` is encoded into compact JSON operations
//!   (`encode`), applied by `runtime/nsh/tree.js` into minimal `setData` paths.
//! - Text is measured via the logic layer's `OffscreenCanvas.measureText` and
//!   broken into lines on the Rust side (`text`).
//! - The platform reports `platform.name == "miniprogram"` and `platform.os`
//!   as the underlying device OS (`ios`, `android`, `macos`, `windows`, `linux`).

mod anim;
#[cfg(all(feature = "browser", target_arch = "wasm32"))]
pub mod browser;
pub mod canvas;
mod effects;
pub mod encode;
#[cfg(target_arch = "wasm32")]
pub mod ffi;
pub mod host_backends;
pub mod text;

use std::sync::{Arc, Mutex};

use nsh_core::{
    EventKind, EventPayload, MountBatch, Points, Size,
    element::{Registry, Root},
    geometry::{Edges, point},
    platform::{ColorScheme, Idiom, Lifecycle, Locale, Os},
};
use nsh_engine::{App, EngineConfig, EngineControl, Environment, LocalEngine, MountSink};
use serde_json::Value;

use crate::host_backends::HostBackends;
use crate::text::{Measure, MiniProgramTextEngine};

/// Platform identifier reported in `platform.name` and selected via
/// `nsh package|run --target miniprogram`.
pub const PLATFORM_NAME: &str = "miniprogram";

/// Device metrics and runtime environment reported by WeChat APIs
/// (`wx.getWindowInfo()`, `wx.getAppBaseInfo()`, `wx.getDeviceInfo()`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Device {
    /// Viewport width in logical pixels (points).
    pub width: f32,
    /// Viewport height in logical pixels (points).
    pub height: f32,
    /// Device pixels per logical pixel.
    pub pixel_ratio: f32,
    /// Whether WeChat dark mode is active.
    pub dark: bool,
    /// Host operating system WeChat runs on.
    pub os: Os,
    /// Safe-area insets `[top, right, bottom, left]` in points.
    pub safe_area: [f32; 4],
    /// Current software keyboard height in points.
    pub keyboard_height: f32,
    /// Active BCP 47 locale tag.
    pub locale: Locale,
    /// Application foreground/background lifecycle state.
    pub lifecycle: Lifecycle,
}

impl Default for Device {
    fn default() -> Self {
        Device {
            width: 375.0,
            height: 667.0,
            pixel_ratio: 2.0,
            dark: false,
            os: Os::Ios,
            safe_area: [0.0; 4],
            keyboard_height: 0.0,
            locale: Locale::EN_US,
            lifecycle: Lifecycle::Active,
        }
    }
}

impl Device {
    /// Builds the NSH `Environment` corresponding to this Mini Program device.
    pub fn environment(&self) -> Environment {
        let mut env = Environment {
            window: Size::new(Points(self.width), Points(self.height)),
            safe_area: Edges {
                top: Points(self.safe_area[0]),
                right: Points(self.safe_area[1]),
                bottom: Points(self.safe_area[2]),
                left: Points(self.safe_area[3]),
            },
            keyboard_height: Points(self.keyboard_height),
            color_scheme: if self.dark {
                ColorScheme::Dark
            } else {
                ColorScheme::Light
            },
            pixel_ratio: self.pixel_ratio,
            locale: self.locale,
            lifecycle: self.lifecycle,
            os: self.os,
            platform: Some(PLATFORM_NAME),
            idiom: Idiom::Phone,
            tab_bar: false,
            clipboard_images: Some(false),
            scheme_links: Some(false),
            audio: cfg!(feature = "browser"),
            web_input: false,
            web_evaluate: false,
            web_views: false,
            shaders: false,
            ..Environment::default()
        };
        env.locale_settings.languages = nsh_core::platform::Languages::one(self.locale);
        env
    }
}

/// Pending outputs accumulated between engine pumps.
#[derive(Default)]
struct Outbox {
    batches: Vec<Value>,
    frame: bool,
    errors: Vec<String>,
    anim: anim::Anim,
}

struct Sink(Arc<Mutex<Outbox>>);

impl MountSink for Sink {
    fn submit(&self, batch: MountBatch) {
        let mut outbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for item in &batch.items {
            outbox.anim.apply(item);
            if encode::item(item).is_none() && !animation(item) {
                skipped(item);
            }
        }
        let mut ops = encode::batch(&batch);
        let animated = outbox.anim.outputs();
        if let Some(list) = ops.as_array_mut() {
            list.extend(animated);
            if !list.is_empty() {
                outbox.batches.push(ops);
            }
        }
    }

    fn request_frame(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).frame = true;
    }

    fn report_error(&self, message: &str) {
        log::error!("{message}");
        let mut outbox = self.0.lock().unwrap_or_else(|e| e.into_inner());
        outbox.errors.push(message.to_owned());
    }
}

fn animation(item: &nsh_core::MountItem) -> bool {
    use nsh_core::MountItem as M;
    matches!(
        item,
        M::Animation(_) | M::AnimationBindings { .. } | M::Gestures { .. } | M::StickyCells { .. }
    )
}

fn skipped(item: &nsh_core::MountItem) {
    use std::{collections::HashSet, sync::OnceLock};
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let debug = format!("{item:?}");
    let kind = debug
        .split(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or_default()
        .to_owned();
    let mut seen = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if seen.insert(kind.clone()) {
        log::info!("not shown on miniprogram yet: MountItem::{kind}");
    }
}

/// Output produced by one engine pump.
#[derive(Debug, Default, PartialEq)]
pub struct Pumped {
    /// Encoded commit batches, one JSON array per commit.
    pub batches: Vec<Value>,
    /// Whether the host should call `frame` on the next display tick.
    pub frame: bool,
    /// Milliseconds until the next timer deadline (`None`: idle until input).
    pub next: Option<f64>,
    /// Runtime error messages to surface to the host.
    pub errors: Vec<String>,
}

/// Running NSH application instance inside WeChat Mini Program.
pub struct Runtime<M: Measure + 'static> {
    engine: LocalEngine<MiniProgramTextEngine<M>>,
    control: EngineControl,
    outbox: Arc<Mutex<Outbox>>,
    device: Device,
}

impl<M: Measure + 'static> Runtime<M> {
    /// Starts a Rust-root app with `ui_sets` on `device`.
    pub fn start(root: Root, ui_sets: Vec<Registry>, device: Device, measure: M) -> Option<Self> {
        Self::start_app(
            App::Rust(root),
            ui_sets,
            device,
            measure,
            HostBackends::default(),
        )
    }

    /// Starts a TSX app (`App::Js`) backed by `nsh_engine::browser::register`.
    #[cfg(feature = "browser")]
    pub fn start_js(
        bundle: nsh_engine::Bundle,
        ui_sets: Vec<Registry>,
        device: Device,
        measure: M,
        backends: HostBackends,
    ) -> Option<Self> {
        Self::start_app(App::Js(bundle), ui_sets, device, measure, backends)
    }

    fn start_app(
        app: App,
        ui_sets: Vec<Registry>,
        device: Device,
        measure: M,
        backends: HostBackends,
    ) -> Option<Self> {
        let outbox = Arc::new(Mutex::new(Outbox::default()));
        let mut config = EngineConfig {
            viewport: Size::new(Points(device.width), Points(device.height)),
            environment: device.environment(),
            header_heights: nsh_core::NO_NATIVE_HEADER,
            ui_sets,
            ..EngineConfig::new(app)
        };
        backends.apply(&mut config);
        let engine = LocalEngine::start(
            config,
            MiniProgramTextEngine::new(measure),
            Sink(outbox.clone()),
        )?;
        let control = engine.control();
        Some(Runtime {
            engine,
            control,
            outbox,
            device,
        })
    }

    /// Runs pending work and returns accumulated render operations and deadlines.
    pub fn pump(&mut self) -> Pumped {
        let deadline = self.engine.pump();
        let mut outbox = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        let finished = outbox.anim.finished();
        if !finished.is_empty() {
            self.control.animations_finished(finished);
        }
        let animating = outbox.anim.animating();
        Pumped {
            batches: std::mem::take(&mut outbox.batches),
            frame: std::mem::take(&mut outbox.frame) || animating,
            next: deadline.map(|at| {
                at.saturating_duration_since(nsh_core::time::Instant::now())
                    .as_secs_f64()
                    * 1000.0
            }),
            errors: std::mem::take(&mut outbox.errors),
        }
    }

    /// Advances animations and delivers a frame tick.
    pub fn frame(&mut self) -> Pumped {
        {
            let mut outbox = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
            if outbox.anim.animating() {
                outbox.anim.tick();
                let ops = outbox.anim.outputs();
                if !ops.is_empty() {
                    outbox.batches.push(Value::Array(ops));
                }
            }
        }
        self.control.frame();
        self.pump()
    }

    /// Dispatches a stateless view event (`onPress`, `onPressIn`, `onPressOut`, `onLongPress`, etc.).
    pub fn event(&mut self, id: u32, kind: &str) -> Pumped {
        if let Some(kind) = EventKind::from_prop(kind) {
            self.control.dispatch_event(id, kind, EventPayload::None);
        } else {
            log::warn!("unknown event {kind}");
        }
        self.pump()
    }

    /// Dispatches a text input event (`onChangeText`, `onSubmitEditing`).
    pub fn text(&mut self, id: u32, kind: &str, text: String, count: u32) -> Pumped {
        match EventKind::from_prop(kind) {
            Some(kind) => self
                .control
                .dispatch_event(id, kind, EventPayload::Text { text, count }),
            None => log::warn!("unknown event {kind}"),
        }
        self.pump()
    }

    /// Updates tracked interaction state bitmask (`pressed`, `focused`).
    pub fn states(&mut self, id: u32, states: u16) -> Pumped {
        self.control.set_states(id, states);
        self.pump()
    }

    /// Reports a scroll view offset change.
    pub fn scroll(&mut self, id: u32, x: f32, y: f32) -> Pumped {
        let offset = point(Points(x), Points(y));
        {
            let mut outbox = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
            if outbox.anim.scrolled(id, offset) {
                let ops = outbox.anim.outputs();
                if !ops.is_empty() {
                    outbox.batches.push(Value::Array(ops));
                }
            }
        }
        self.control.scroll(id, offset, 0);
        self.pump()
    }

    /// Updates viewport dimensions, appearance, and host OS.
    pub fn set_device(
        &mut self,
        width: f32,
        height: f32,
        pixel_ratio: f32,
        dark: bool,
        os: Os,
    ) -> Pumped {
        self.device.width = width;
        self.device.height = height;
        self.device.pixel_ratio = pixel_ratio;
        self.device.dark = dark;
        self.device.os = os;
        self.control
            .resize(Size::new(Points(width), Points(height)));
        self.control.set_environment(self.device.environment());
        self.pump()
    }

    /// Updates safe-area insets `[top, right, bottom, left]` in points.
    pub fn set_safe_area(&mut self, top: f32, right: f32, bottom: f32, left: f32) -> Pumped {
        self.device.safe_area = [top, right, bottom, left];
        self.control.set_environment(self.device.environment());
        self.pump()
    }

    /// Updates software keyboard height in points.
    pub fn set_keyboard_height(&mut self, height: f32) -> Pumped {
        self.device.keyboard_height = height.max(0.0);
        self.control.set_environment(self.device.environment());
        self.pump()
    }

    /// Updates application lifecycle state (`Active`, `Inactive`, `Background`).
    pub fn set_lifecycle(&mut self, lifecycle: Lifecycle) -> Pumped {
        self.device.lifecycle = lifecycle;
        self.control.set_environment(self.device.environment());
        self.pump()
    }

    /// Updates host locale from a BCP 47 tag (e.g. `"zh-CN"`, `"en-US"`).
    pub fn set_locale(&mut self, tag: &str) -> Pumped {
        if let Some(locale) = Locale::parse(tag) {
            self.device.locale = locale;
            self.control.set_environment(self.device.environment());
        }
        self.pump()
    }
}

/// Registers a Rust-root NSH app inside the Mini Program WASM runner.
#[macro_export]
macro_rules! app {
    ($sets:expr, $root:expr) => {
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn nsh_mp_init() {
            $crate::ffi::set_app(|| ($sets, $root));
        }
    };
}

/// Registers a TSX NSH app (`feature = "browser"`) inside the Mini Program
/// WASM runner, anchoring both `nsh_mp_*` and `nsh_browser_*` exports.
#[cfg(feature = "browser")]
#[macro_export]
macro_rules! tsx_app {
    () => {
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn nsh_mp_init() {
            $crate::ffi::init_tsx();
        }
    };
}

#[cfg(test)]
mod tests {
    use nsh_core::prelude::*;

    use super::*;
    use crate::text::ApproxMeasure;

    #[component]
    fn Counter() -> impl IntoElement {
        let count = signal(0);
        view()
            .test_id("button")
            .bg(rgb(0x2563eb))
            .on_press(move || count.update(|n| *n += 1))
            .child(text(move || format!("Count {}", count.get())))
    }

    fn texts(pumped: &Pumped) -> Vec<String> {
        pumped
            .batches
            .iter()
            .flat_map(|b| b.as_array().unwrap().clone())
            .filter(|op| op[0] == "t")
            .flat_map(|op| {
                op[2]["runs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|l| l[0].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn an_app_renders_and_answers_presses() {
        let mut runtime = Runtime::start(
            Root::of::<Counter>(),
            Vec::new(),
            Device::default(),
            ApproxMeasure,
        )
        .unwrap();
        let first = runtime.pump();
        assert_eq!(texts(&first), ["Count 0"]);
        let ops: Vec<Value> = first
            .batches
            .iter()
            .flat_map(|b| b.as_array().unwrap().clone())
            .collect();
        let button = ops
            .iter()
            .find(|op| op[0] == "e" && op[2].as_u64().unwrap() & 1 == 1)
            .map(|op| op[1].as_u64().unwrap() as u32)
            .expect("a view reporting presses");
        assert!(ops.iter().any(|op| op[0] == "s"
            && op[1] == button
            && op[2] == "background-color:rgb(37,99,235);"));
        let pressed = runtime.event(button, "onPress");
        assert_eq!(texts(&pressed), ["Count 1"]);
    }

    #[test]
    fn device_environment_sets_platform_and_capabilities() {
        let device = Device {
            os: Os::Android,
            safe_area: [44.0, 0.0, 34.0, 0.0],
            keyboard_height: 280.0,
            locale: Locale::parse("zh_CN").unwrap(),
            lifecycle: Lifecycle::Background,
            ..Device::default()
        };
        let env = device.environment();
        assert_eq!(env.platform_name(), "miniprogram");
        assert_eq!(env.os, Os::Android);
        assert!(!env.desktop());
        assert!(!env.tab_bar);
        assert_eq!(env.clipboard_images, Some(false));
        assert_eq!(env.scheme_links, Some(false));
        assert!(!env.web_views);
        assert!(!env.shaders);
        assert_eq!(env.safe_area.top.0, 44.0);
        assert_eq!(env.safe_area.bottom.0, 34.0);
        assert_eq!(env.keyboard_height.0, 280.0);
        assert_eq!(env.locale.as_str(), "zh-CN");
        assert_eq!(env.lifecycle, Lifecycle::Background);
    }
}
