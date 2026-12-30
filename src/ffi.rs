//! WebAssembly FFI boundary between the Mini Program runtime (`runtime/nsh/nsh-mp.js`)
//! and the NSH engine inside WASM.
//!
//! Exports: `nsh_mp_{alloc,free,init,start,stop,pump,frame,event,text,states,scroll,
//! device,lifecycle,safe_area,keyboard,locale,host_reply,audio_event}`, plus
//! `nsh_browser_*` when compiled with feature `browser`.
//!
//! Imports:
//! - `nsh`: `now_ms`, `date_now_ms`, `local_offset` (from `nsh-core` / `nsh-base`)
//! - `nsh_mp`: `submit`, `request_frame`, `schedule`, `report_error`, `measure_text`,
//!   `log`, plus host capability hooks under feature `browser`
//! - `nsh_browser`: `value` (under feature `browser`)

use std::cell::RefCell;

use nsh_core::{
    element::{Registry, Root},
    platform::{Lifecycle, Os},
};

use crate::{Device, Pumped, Runtime, text::Measure};

#[link(wasm_import_module = "nsh_mp")]
unsafe extern "C" {
    #[link_name = "submit"]
    fn js_submit(json: *const u8, len: usize);
    #[link_name = "request_frame"]
    fn js_request_frame();
    #[link_name = "schedule"]
    fn js_schedule(delay_ms: f64);
    #[link_name = "report_error"]
    fn js_report_error(message: *const u8, len: usize);
    #[link_name = "measure_text"]
    fn js_measure_text(font: *const u8, font_len: usize, text: *const u8, text_len: usize) -> f64;
    #[link_name = "log"]
    fn js_log(level: u32, message: *const u8, len: usize);
    #[link_name = "parse_url"]
    fn js_parse_url(
        input: *const u8,
        input_len: usize,
        base: *const u8,
        base_len: usize,
        out: *mut u8,
        out_len: usize,
    ) -> usize;
}

#[cfg(feature = "browser")]
#[link(wasm_import_module = "nsh_mp")]
unsafe extern "C" {
    #[link_name = "request_pump"]
    fn js_request_pump();
    #[link_name = "storage_load"]
    fn js_storage_load(prefix: *const u8, len: usize) -> i32;
    #[link_name = "storage_set"]
    fn js_storage_set(
        prefix: *const u8,
        prefix_len: usize,
        key: *const u8,
        key_len: usize,
        value: *const u8,
        value_len: usize,
    ) -> i32;
    #[link_name = "storage_remove"]
    fn js_storage_remove(
        prefix: *const u8,
        prefix_len: usize,
        key: *const u8,
        key_len: usize,
    ) -> i32;
    #[link_name = "storage_clear"]
    fn js_storage_clear(prefix: *const u8, prefix_len: usize) -> i32;
    #[link_name = "clipboard_get"]
    fn js_clipboard_get() -> i32;
    #[link_name = "clipboard_set"]
    fn js_clipboard_set(text: *const u8, len: usize, present: u32);
    #[link_name = "pick_media"]
    fn js_pick_media(request_id: u32, limit: u32);
    #[link_name = "audio_cmd"]
    fn js_audio_cmd(json: *const u8, len: usize);
}

/// Measures text via the Mini Program's logic-layer `OffscreenCanvas`.
pub(crate) struct HostMeasure;

impl Measure for HostMeasure {
    fn width(&self, font: &str, text: &str) -> f32 {
        measure_text(font, text)
    }
}

pub(crate) fn measure_text(font: &str, text: &str) -> f32 {
    // SAFETY: both slices remain live for the synchronous JS call.
    unsafe { js_measure_text(font.as_ptr(), font.len(), text.as_ptr(), text.len()) as f32 }
}

type MakeApp = Box<dyn Fn() -> (Vec<Registry>, Root)>;

thread_local! {
    static APP: RefCell<Option<MakeApp>> = RefCell::new(None);
    static RUNTIME: RefCell<Option<Runtime<HostMeasure>>> = const { RefCell::new(None) };
    static SYNC_REPLY: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub(crate) fn os_of(code: u32) -> Os {
    match code {
        1 => Os::Android,
        2 => Os::MacOs,
        3 => Os::Windows,
        4 => Os::Linux,
        _ => Os::Ios,
    }
}

fn lifecycle_of(code: u32) -> Lifecycle {
    match code {
        1 => Lifecycle::Inactive,
        2 => Lifecycle::Background,
        _ => Lifecycle::Active,
    }
}

/// Registers the Rust-root factory called by `nsh_mp_start`.
pub fn set_app(make: impl Fn() -> (Vec<Registry>, Root) + 'static) {
    APP.with(|a| *a.borrow_mut() = Some(Box::new(make)));
}

/// Initializes logging and anchors `nsh_browser_*` exports for TSX runners.
#[cfg(feature = "browser")]
pub fn init_tsx() {
    init_logging();
    crate::browser::ensure_linked();
}

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let message = format!("[{}] {}", record.target(), record.args());
        // SAFETY: live UTF-8 slice read synchronously by JS.
        unsafe { js_log(record.level() as u32, message.as_ptr(), message.len()) };
    }

    fn flush(&self) {}
}

static LOGGER: Logger = Logger;

pub(crate) fn init_logging() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = log::set_logger(&LOGGER);
        log::set_max_level(log::LevelFilter::Info);
        std::panic::set_hook(Box::new(|info| {
            report_error(&format!("nsh panicked: {info}"))
        }));
        nsh_core::url_host::set_parser(parse_url);
    });
}

/// Host URL parser backing `nsh-core`'s `url-host` feature via JS `new URL(...)`.
fn parse_url(input: &str, base: Option<&str>) -> Result<String, String> {
    let (base_ptr, base_len) = match base {
        Some("") => return Err("invalid base URL".into()),
        Some(base) => (base.as_ptr(), base.len()),
        None => (std::ptr::null(), 0),
    };
    let mut buf = vec![
        0u8;
        input
            .len()
            .saturating_add(base_len)
            .saturating_add(33)
            .max(256)
    ];
    loop {
        // SAFETY: `input` and `base` stay live for the synchronous JS call;
        // JS writes `[status_byte, utf8_bytes...]` only if `total <= buf.len()`.
        let len = unsafe {
            js_parse_url(
                input.as_ptr(),
                input.len(),
                base_ptr,
                base_len,
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        if len == 0 {
            return Err("invalid URL".into());
        }
        if len <= buf.len() {
            let tag = buf[0];
            let text = std::str::from_utf8(&buf[1..len])
                .map(str::to_owned)
                .unwrap_or_else(|_| "invalid URL".into());
            return if tag == 0 { Ok(text) } else { Err(text) };
        }
        buf.resize(len, 0);
    }
}

pub(crate) fn report_error(message: &str) {
    // SAFETY: live UTF-8 slice read synchronously by JS.
    unsafe { js_report_error(message.as_ptr(), message.len()) };
}

#[cfg(feature = "browser")]
pub(crate) fn request_pump() {
    // SAFETY: host callback without pointer arguments.
    unsafe { js_request_pump() };
}

#[cfg(feature = "browser")]
fn take_sync_reply() -> Option<String> {
    SYNC_REPLY.with(|slot| slot.borrow_mut().take())
}

#[cfg(feature = "browser")]
pub(crate) fn storage_load(prefix: &str) -> Result<String, String> {
    SYNC_REPLY.with(|slot| *slot.borrow_mut() = None);
    // SAFETY: live UTF-8 slice read synchronously by JS.
    let ok = unsafe { js_storage_load(prefix.as_ptr(), prefix.len()) };
    let reply = take_sync_reply().unwrap_or_default();
    if ok != 0 { Ok(reply) } else { Err(reply) }
}

#[cfg(feature = "browser")]
pub(crate) fn storage_set(prefix: &str, key: &str, value: &str) -> Result<(), String> {
    SYNC_REPLY.with(|slot| *slot.borrow_mut() = None);
    // SAFETY: live UTF-8 slices read synchronously by JS.
    let ok = unsafe {
        js_storage_set(
            prefix.as_ptr(),
            prefix.len(),
            key.as_ptr(),
            key.len(),
            value.as_ptr(),
            value.len(),
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(take_sync_reply().unwrap_or_else(|| "storage write failed".into()))
    }
}

#[cfg(feature = "browser")]
pub(crate) fn storage_remove(prefix: &str, key: &str) -> Result<(), String> {
    SYNC_REPLY.with(|slot| *slot.borrow_mut() = None);
    // SAFETY: live UTF-8 slices read synchronously by JS.
    let ok = unsafe { js_storage_remove(prefix.as_ptr(), prefix.len(), key.as_ptr(), key.len()) };
    if ok != 0 {
        Ok(())
    } else {
        Err(take_sync_reply().unwrap_or_else(|| "storage remove failed".into()))
    }
}

#[cfg(feature = "browser")]
pub(crate) fn storage_clear(prefix: &str) -> Result<(), String> {
    SYNC_REPLY.with(|slot| *slot.borrow_mut() = None);
    // SAFETY: live UTF-8 slice read synchronously by JS.
    let ok = unsafe { js_storage_clear(prefix.as_ptr(), prefix.len()) };
    if ok != 0 {
        Ok(())
    } else {
        Err(take_sync_reply().unwrap_or_else(|| "storage clear failed".into()))
    }
}

#[cfg(feature = "browser")]
pub(crate) fn clipboard_get() -> Option<String> {
    SYNC_REPLY.with(|slot| *slot.borrow_mut() = None);
    // SAFETY: synchronous host query.
    let ok = unsafe { js_clipboard_get() };
    if ok != 0 { take_sync_reply() } else { None }
}

#[cfg(feature = "browser")]
pub(crate) fn clipboard_set(text: Option<&str>) {
    match text {
        // SAFETY: live UTF-8 slice read synchronously by JS.
        Some(t) => unsafe { js_clipboard_set(t.as_ptr(), t.len(), 1) },
        None => unsafe { js_clipboard_set(std::ptr::null(), 0, 0) },
    }
}

#[cfg(feature = "browser")]
pub(crate) fn pick_media(request_id: u32, limit: u32) {
    // SAFETY: primitive integer arguments.
    unsafe { js_pick_media(request_id, limit) };
}

#[cfg(feature = "browser")]
pub(crate) fn audio_cmd(json: &str) {
    // SAFETY: live UTF-8 slice read synchronously by JS.
    unsafe { js_audio_cmd(json.as_ptr(), json.len()) };
}

fn deliver(pumped: Pumped) {
    for batch in pumped.batches {
        let json = batch.to_string();
        // SAFETY: live UTF-8 slice read synchronously by JS.
        unsafe { js_submit(json.as_ptr(), json.len()) };
    }
    for error in pumped.errors {
        report_error(&error);
    }
    if pumped.frame {
        // SAFETY: host callback without arguments.
        unsafe { js_request_frame() };
    }
    // SAFETY: host callback taking one f64.
    unsafe { js_schedule(pumped.next.unwrap_or(-1.0)) };
}

fn with_runtime(f: impl FnOnce(&mut Runtime<HostMeasure>) -> Pumped) {
    let pumped = RUNTIME.with(|r| r.borrow_mut().as_mut().map(f));
    if let Some(pumped) = pumped {
        deliver(pumped);
    }
}

/// Returns the `nsh/base` UI-set registry trimmed to mobile/Mini Program parts,
/// omitting desktop-only widgets (`dock`, `resizable`, `pickers`/`chrono`,
/// `color_picker`, `table`, `command`, `combobox`).
#[cfg(feature = "browser")]
pub(crate) fn miniprogram_base_registry() -> Registry {
    nsh_base::registry_of([
        nsh_base::parts::core,
        nsh_base::parts::menu,
        nsh_base::parts::overlays,
        nsh_base::parts::select,
        nsh_base::parts::toast,
        nsh_base::parts::carousel,
        nsh_base::parts::tree,
        nsh_base::parts::fields,
        nsh_base::parts::text_view,
        nsh_base::parts::data_table,
    ])
}

/// Starts a TSX app (`App::Js`) via `nsh_engine::browser`.
#[cfg(feature = "browser")]
pub(crate) fn start_browser(
    bundle: nsh_engine::Bundle,
    app_id: Option<&str>,
    device: Device,
) -> Result<(), String> {
    init_logging();
    let ui_sets = vec![miniprogram_base_registry()];
    let backends = crate::host_backends::wasm::backends(app_id);
    let runtime = Runtime::start_js(bundle, ui_sets, device, HostMeasure, backends)
        .ok_or_else(|| "browser engine failed to start".to_owned())?;
    RUNTIME.with(|r| *r.borrow_mut() = Some(runtime));
    with_runtime(Runtime::pump);
    Ok(())
}

/// Allocates `len` bytes in WASM linear memory for JS string passing.
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_alloc(len: usize) -> *mut u8 {
    let mut buffer = Vec::<u8>::with_capacity(len.max(1));
    let ptr = buffer.as_mut_ptr();
    std::mem::forget(buffer);
    ptr
}

/// Frees memory allocated by `nsh_mp_alloc`.
///
/// # Safety
///
/// `ptr` must have been returned by `nsh_mp_alloc(len)` and not freed before.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nsh_mp_free(ptr: *mut u8, len: usize) {
    // SAFETY: guaranteed by caller.
    drop(unsafe { Vec::from_raw_parts(ptr, 0, len.max(1)) });
}

/// Starts a Rust-root app on a page `width` x `height` px; returns 1 on success.
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_start(
    width: f32,
    height: f32,
    pixel_ratio: f32,
    dark: u32,
    os: u32,
) -> u32 {
    init_logging();
    let Some((sets, root)) = APP.with(|a| a.borrow().as_ref().map(|make| make())) else {
        report_error("this module has no app: its runner calls `nsh_platform_miniprogram::app!`");
        return 0;
    };
    let device = Device {
        width,
        height,
        pixel_ratio,
        dark: dark != 0,
        os: os_of(os),
        ..Device::default()
    };
    let Some(runtime) = Runtime::start(root, sets, device, HostMeasure) else {
        return 0;
    };
    RUNTIME.with(|r| *r.borrow_mut() = Some(runtime));
    with_runtime(Runtime::pump);
    1
}

/// Stops and drops the running engine instance.
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_stop() {
    RUNTIME.with(|r| *r.borrow_mut() = None);
}

/// Pumps pending engine tasks and timers.
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_pump() {
    with_runtime(Runtime::pump);
}

/// Advances animations and delivers a display frame tick.
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_frame() {
    with_runtime(Runtime::frame);
}

/// Dispatches an event on view `id` named by its prop (`onPress`, etc.).
///
/// # Safety
///
/// `name..name + len` must be valid UTF-8 memory from `nsh_mp_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nsh_mp_event(id: u32, name: *const u8, len: usize) {
    // SAFETY: guaranteed by caller.
    let bytes = unsafe { std::slice::from_raw_parts(name, len) };
    let name = String::from_utf8_lossy(bytes).into_owned();
    with_runtime(|r| r.event(id, &name));
}

/// Dispatches a text input event (`onChangeText`, `onSubmitEditing`).
///
/// # Safety
///
/// Both pointer ranges must be valid UTF-8 memory from `nsh_mp_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nsh_mp_text(
    id: u32,
    name: *const u8,
    name_len: usize,
    text: *const u8,
    text_len: usize,
    count: u32,
) {
    // SAFETY: guaranteed by caller.
    let (name, text) = unsafe {
        (
            std::slice::from_raw_parts(name, name_len),
            std::slice::from_raw_parts(text, text_len),
        )
    };
    let name = String::from_utf8_lossy(name).into_owned();
    let text = String::from_utf8_lossy(text).into_owned();
    with_runtime(|r| r.text(id, &name, text, count));
}

/// Updates interaction states bitmask on view `id`.
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_states(id: u32, states: u32) {
    with_runtime(|r| r.states(id, states as u16));
}

/// Reports scroll position `(x, y)` on scroll view `id`.
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_scroll(id: u32, x: f32, y: f32) {
    with_runtime(|r| r.scroll(id, x, y));
}

/// Updates viewport size, pixel ratio, appearance, and host OS.
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_device(width: f32, height: f32, pixel_ratio: f32, dark: u32, os: u32) {
    with_runtime(|r| r.set_device(width, height, pixel_ratio, dark != 0, os_of(os)));
}

/// Updates safe-area insets in points.
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_safe_area(top: f32, right: f32, bottom: f32, left: f32) {
    with_runtime(|r| r.set_safe_area(top, right, bottom, left));
}

/// Updates software keyboard height in points.
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_keyboard(height: f32) {
    with_runtime(|r| r.set_keyboard_height(height));
}

/// Updates lifecycle state (`0` active, `1` inactive, `2` background).
#[unsafe(no_mangle)]
pub extern "C" fn nsh_mp_lifecycle(state: u32) {
    with_runtime(|r| r.set_lifecycle(lifecycle_of(state)));
}

/// Updates host BCP 47 locale tag.
///
/// # Safety
///
/// `ptr..ptr + len` must be valid UTF-8 memory from `nsh_mp_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nsh_mp_locale(ptr: *const u8, len: usize) {
    // SAFETY: guaranteed by caller.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let tag = String::from_utf8_lossy(bytes).into_owned();
    with_runtime(|r| r.set_locale(&tag));
}

/// Supplies either a synchronous host reply (`id == 0`) or settles an async
/// host capability call (`id > 0`, e.g. media picker).
///
/// # Safety
///
/// `ptr..ptr + len` must be valid UTF-8 memory from `nsh_mp_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nsh_mp_host_reply(id: u32, ok: u32, ptr: *const u8, len: usize) {
    // SAFETY: guaranteed by caller.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let payload = String::from_utf8_lossy(bytes).into_owned();
    if id == 0 {
        SYNC_REPLY.with(|slot| *slot.borrow_mut() = Some(payload));
        return;
    }
    #[cfg(feature = "browser")]
    {
        crate::host_backends::wasm::resolve_pick(id, ok != 0, &payload);
        with_runtime(Runtime::pump);
    }
    #[cfg(not(feature = "browser"))]
    let _ = (ok, payload);
}

/// Delivers an audio player event from WeChat `InnerAudioContext`.
///
/// # Safety
///
/// `ptr..ptr + len` must be valid UTF-8 memory from `nsh_mp_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nsh_mp_audio_event(id: u32, ptr: *const u8, len: usize) {
    // SAFETY: guaranteed by caller.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let payload = String::from_utf8_lossy(bytes).into_owned();
    #[cfg(feature = "browser")]
    {
        crate::host_backends::wasm::deliver_audio_event(id, &payload);
        with_runtime(Runtime::pump);
    }
    #[cfg(not(feature = "browser"))]
    let _ = (id, payload);
}
