//! The functions of Native.kt. Nothing here may panic: that would close the app.
//!
//! A handle is a `Session` on the heap. Only the main thread has it. With handle 0, which `open`
//! returns for impossible arguments, every function does nothing.
use crate::codec::{monotonic_ns, Choice, Video, Window};
use crate::control::{Control, Options};
use crate::gesture::{p, Mode, P};
use crate::link::{Hooks, Link, Meter, Settings, Status};
use crate::pairing;
use jni_sys::*;
use proto::wire::CursorShape;
use std::ffi::{c_void, CStr};
use std::ptr::null_mut;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

type Env = *mut JNIEnv;

/// Calls a function of the JNI. Android fills in every one of them.
macro_rules! java {
    ($env:expr, $name:ident $(, $argument:expr)*) => {
        ((**$env).$name.unwrap_unchecked())($env $(, $argument)*)
    };
}

// Places in `out`, as in Native.kt.
const OUT_SIZE: usize = 13;
/// More fingers than any phone reports.
const FINGERS: usize = 16;
/// More text than one paste should type.
const MAX_TEXT: i32 = 100_000;
const MAX_HOSTS: i32 = 64;

// From Java and back

unsafe fn length(env: Env, array: jarray) -> i32 {
    if array.is_null() {
        0
    } else {
        java!(env, GetArrayLength, array).max(0)
    }
}

unsafe fn string(env: Env, s: jstring) -> String {
    if s.is_null() {
        return String::new();
    }
    let n = java!(env, GetStringLength, s).clamp(0, MAX_TEXT);
    let mut units = vec![0u16; n as usize];
    java!(env, GetStringRegion, s, 0, n, units.as_mut_ptr());
    String::from_utf16_lossy(&units)
}

/// Null if Java is out of memory. Java then throws when this returns.
unsafe fn strings(env: Env, texts: &[String]) -> jobjectArray {
    let class = java!(env, FindClass, c"java/lang/String".as_ptr());
    if class.is_null() {
        return null_mut();
    }
    let array = java!(env, NewObjectArray, texts.len() as jsize, class, null_mut());
    if array.is_null() {
        return array;
    }
    for (i, t) in texts.iter().enumerate() {
        let units: Vec<u16> = t.encode_utf16().collect();
        let s = java!(env, NewString, units.as_ptr(), units.len() as jsize);
        if s.is_null() {
            return null_mut();
        }
        java!(env, SetObjectArrayElement, array, i as jsize, s);
        java!(env, DeleteLocalRef, s);
    }
    array
}

/// SystemClock.uptimeMillis() / 1000.0, the clock of all times here.
fn now() -> f64 {
    (monotonic_ns() / 1_000_000) as f64 / 1000.0
}

/// `value` if it is a sensible number.
fn within(value: f32, low: f64, high: f64, otherwise: f64) -> f64 {
    let v = value as f64;
    if v.is_finite() && v > 0.0 {
        v.clamp(low, high)
    } else {
        otherwise
    }
}

fn settings(max_kbps: jint, max_width: jint, hevc: jboolean) -> Settings {
    Settings { max_kbps: max_kbps.max(0) as u32, max_width: max_width.clamp(0, u16::MAX as i32) as u16, hevc: hevc != 0 }
}

fn options(touch: jboolean, natural_scroll: jboolean, speed: jfloat) -> Options {
    let mode = if touch != 0 { Mode::Touch } else { Mode::Trackpad };
    Options { mode, natural_scroll: natural_scroll != 0, speed: within(speed, 0.1, 10.0, 1.0) }
}

// Telling Java that there is news

struct Waker {
    vm: *mut JavaVM,
    /// A global reference to the Native.Wake.
    wake: jobject,
    method: jmethodID,
}

// SAFETY: the JavaVM, global references and method ids may be used on every thread.
unsafe impl Send for Waker {}
unsafe impl Sync for Waker {}

impl Waker {
    unsafe fn new(env: Env, wake: jobject) -> Option<Self> {
        if wake.is_null() {
            return None;
        }
        let class = java!(env, GetObjectClass, wake);
        let method = java!(env, GetMethodID, class, c"wake".as_ptr(), c"()V".as_ptr());
        java!(env, DeleteLocalRef, class);
        let mut vm = null_mut();
        if method.is_null() || java!(env, GetJavaVM, &mut vm) != JNI_OK {
            return None;
        }
        let wake = java!(env, NewGlobalRef, wake);
        (!wake.is_null()).then_some(Self { vm, wake, method })
    }

    /// Null on a thread that Java does not know.
    unsafe fn env(&self) -> Env {
        let mut env: *mut c_void = null_mut();
        match java!(self.vm, GetEnv, &mut env, JNI_VERSION_1_6) {
            JNI_OK => env.cast(),
            _ => null_mut(),
        }
    }

    unsafe fn attach(&self, name: &CStr) -> Env {
        let mut env: *mut c_void = null_mut();
        let mut about = JavaVMAttachArgs { version: JNI_VERSION_1_6, name: name.as_ptr().cast_mut(), group: null_mut() };
        match java!(self.vm, AttachCurrentThread, &mut env, (&raw mut about).cast()) {
            JNI_OK => env.cast(),
            _ => null_mut(),
        }
    }
}

impl Hooks for Waker {
    fn wake(&self) {
        // SAFETY: the reference and the method belong together and live as long as `self`.
        unsafe {
            let env = self.env();
            if env.is_null() {
                return;
            }
            java!(env, CallVoidMethodA, self.wake, self.method, std::ptr::null());
            // This thread never returns to Java, so nobody else would deal with it.
            if java!(env, ExceptionCheck) != JNI_FALSE {
                java!(env, ExceptionClear);
            }
        }
    }

    fn thread_starts(&self) {
        // SAFETY: undone in `thread_ends`, on the same thread.
        unsafe { self.attach(c"Stripes network") };
    }

    fn thread_ends(&self) {
        // SAFETY: no Java code is running on this thread.
        unsafe {
            if !self.env().is_null() {
                java!(self.vm, DetachCurrentThread);
            }
        }
    }
}

impl Drop for Waker {
    fn drop(&mut self) {
        // SAFETY: nobody uses the reference any more. This is normally the main thread.
        unsafe {
            let known = self.env();
            let env = if known.is_null() { self.attach(c"Stripes") } else { known };
            if env.is_null() {
                return;
            }
            java!(env, DeleteGlobalRef, self.wake);
            if known.is_null() {
                java!(self.vm, DetachCurrentThread);
            }
        }
    }
}

// One connection

struct Session {
    link: Arc<Link>,
    thread: JoinHandle<()>,
    video: Video,
    control: Control,
    /// Pixels in one dp.
    density: f64,
    max_width: u32,
    // From the last `news`.
    status: Status,
    screen: (u16, u16),
    shape: Option<Arc<CursorShape>>,
    /// Counts the pictures of the cursor. The PC's own numbers start again when it does.
    shapes: u32,
}

impl Session {
    /// # Safety
    /// `handle` is 0 or from `open`, and `close` was not called with it yet.
    unsafe fn at<'a>(handle: jlong) -> Option<&'a mut Self> {
        (handle as usize as *mut Self).as_mut()
    }

    /// Ends a call: tells Kotlin where everything goes and what to do next.
    unsafe fn answer(&mut self, env: Env, out: jfloatArray) -> jint {
        let (place, d) = (self.control.place(), self.density);
        // Rounded up, or `tick` would come too early and have to be called again.
        let tick = self.control.deadline().map_or(-1.0, |at| ((at - now()) * 1000.0).ceil().max(0.0));
        let shape = self.shape.as_ref().map_or((0, 0), |s| (s.width, s.height));
        let values: [f32; OUT_SIZE] = [
            (place.video.x * d) as f32,
            (place.video.y * d) as f32,
            (place.scale * d) as f32,
            (place.cursor.x * d) as f32,
            (place.cursor.y * d) as f32,
            place.cursor_visible as u8 as f32,
            tick as f32,
            self.screen.0 as f32,
            self.screen.1 as f32,
            self.status as u8 as f32,
            self.shapes as f32,
            shape.0 as f32,
            shape.1 as f32,
        ];
        let n = length(env, out).min(OUT_SIZE as i32);
        if n > 0 {
            java!(env, SetFloatArrayRegion, out, 0, n, values.as_ptr());
        }
        self.control.flags() as jint
    }

    /// Pixels to dp.
    fn point(&self, x: f32, y: f32) -> P {
        let dp = |v: f32| if v.is_finite() { v as f64 / self.density } else { 0.0 };
        p(dp(x), dp(y))
    }

    /// Has to look every time it is called: after a short interruption the link says first that it was
    /// interrupted, and wakes again to say that it is back.
    fn news(&mut self, time: f64) {
        let view = self.link.view();
        self.status = view.status;
        if let Some(s) = &view.state {
            self.screen = (s.width, s.height);
            self.expect_size();
        }
        if let Some(new) = &view.shape {
            if !self.shape.as_ref().is_some_and(|old| Arc::ptr_eq(old, new)) {
                self.shape = Some(new.clone());
                self.shapes += 1;
            }
        }
        self.control.host(view, &*self.link, time);
    }

    /// The PC makes the video smaller than its screen if it was asked to.
    fn expect_size(&self) {
        let (w, h) = (self.screen.0 as u32, self.screen.1 as u32);
        if w == 0 || h == 0 {
            return;
        }
        let width = if self.max_width == 0 { w } else { w.min(self.max_width.max(320)) };
        self.video.size((width & !1).max(2), ((h * width / w) & !1).max(2));
    }
}

/// Runs `$do` on the session and answers. Without a session, `out` stays as it is.
macro_rules! session {
    ($env:ident, $handle:ident, $out:ident, |$s:ident| $do:expr) => {
        match Session::at($handle) {
            Some($s) => {
                $do;
                $s.answer($env, $out)
            }
            None => 0,
        }
    };
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_parse(env: Env, _: jobject, text: jstring) -> jobjectArray {
    let answer = match pairing::parse(&string(env, text)) {
        Ok(code) => {
            let key = code.key.iter().map(|b| format!("{b:02x}")).collect();
            let mut v = vec![code.name, code.port.to_string(), key];
            v.extend(code.addresses.iter().map(|a| a.to_string()));
            v
        }
        Err(problem) => vec![(problem as u8).to_string()],
    };
    strings(env, &answer)
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_open(
    env: Env, _: jobject, key: jbyteArray, port: jint, hosts: jobjectArray, max_kbps: jint, max_width: jint, use_hevc: jboolean,
    touch_mode: jboolean, natural_scroll: jboolean, speed: jfloat, density: jfloat, refresh_hz: jfloat, avc: jstring, hevc: jstring,
    low_latency: jint, sdk: jint, wake: jobject,
) -> jlong {
    let port = u16::try_from(port).unwrap_or(0);
    if length(env, key) != 32 || port == 0 {
        return 0;
    }
    let mut secret = [0u8; 32];
    java!(env, GetByteArrayRegion, key, 0, 32, secret.as_mut_ptr().cast());
    let mut names = Vec::new();
    for i in 0..length(env, hosts).min(MAX_HOSTS) {
        let host = java!(env, GetObjectArrayElement, hosts, i);
        if !host.is_null() {
            names.push(string(env, host));
            java!(env, DeleteLocalRef, host);
        }
    }
    let Some(waker) = Waker::new(env, wake) else { return 0 };

    let refresh_hz = within(refresh_hz, 30.0, 240.0, 60.0);
    let settings = settings(max_kbps, max_width, use_hevc);
    let meter = Arc::new(Meter::default());
    let choice = Choice { names: [string(env, avc), string(env, hevc)], low_latency: low_latency as u32, sdk, refresh_hz };
    let (video, decoder) = Video::new(choice, meter.clone());
    let (link, thread) = Link::start(secret, port, names, settings, meter, Box::new(decoder), Box::new(waker));
    let session = Session {
        link,
        thread,
        video,
        control: Control::new(options(touch_mode, natural_scroll, speed), 1.0 / refresh_hz),
        density: within(density, 0.1, 20.0, 1.0),
        max_width: settings.max_width as u32,
        status: Status::Connecting,
        screen: (0, 0),
        shape: None,
        shapes: 0,
    };
    Box::into_raw(Box::new(session)) as usize as jlong
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_close(_: Env, _: jobject, handle: jlong) {
    if handle == 0 {
        return;
    }
    let mut s = *Box::from_raw(handle as usize as *mut Session);
    s.control.let_go(&*s.link, now());
    // Everything ends at the same time, so that this waits only for the slowest.
    s.video.end();
    s.link.stop();
    let _ = s.thread.join();
    // A decoder that takes longer goes on closing by itself. It holds on to all it still needs.
    s.video.wait(Duration::from_millis(300));
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_stream(
    _: Env, _: jobject, handle: jlong, max_kbps: jint, max_width: jint, use_hevc: jboolean,
) {
    if let Some(s) = Session::at(handle) {
        let settings = settings(max_kbps, max_width, use_hevc);
        s.link.set(settings);
        s.max_width = settings.max_width as u32;
        s.expect_size();
    }
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_input(
    _: Env, _: jobject, handle: jlong, touch_mode: jboolean, natural_scroll: jboolean, speed: jfloat,
) {
    if let Some(s) = Session::at(handle) {
        s.control.set(options(touch_mode, natural_scroll, speed), &*s.link, now());
    }
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_surface(env: Env, _: jobject, handle: jlong, surface: jobject) {
    if let Some(s) = Session::at(handle) {
        let window = if surface.is_null() { None } else { Window::new(env.cast(), surface.cast()) };
        s.video.surface(window);
    }
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_layout(
    env: Env, _: jobject, handle: jlong, width: jint, height: jint, clear_top: jint, clear_bottom: jint, out: jfloatArray,
) -> jint {
    session!(env, handle, out, |s| {
        let d = s.density;
        s.control.layout(p(width as f64 / d, height as f64 / d), (clear_top as f64 / d, clear_bottom as f64 / d))
    })
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_news(env: Env, _: jobject, handle: jlong, time: jdouble, out: jfloatArray) -> jint {
    session!(env, handle, out, |s| s.news(time))
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_touch(
    env: Env, _: jobject, handle: jlong, kind: jint, ids: jintArray, xy: jfloatArray, count: jint, time: jdouble, out: jfloatArray,
) -> jint {
    session!(env, handle, out, |s| {
        let n = count.min(length(env, ids)).min(length(env, xy) / 2).clamp(0, FINGERS as i32);
        let (mut names, mut places) = ([0; FINGERS], [0.0; 2 * FINGERS]);
        if n > 0 {
            java!(env, GetIntArrayRegion, ids, 0, n, names.as_mut_ptr());
            java!(env, GetFloatArrayRegion, xy, 0, 2 * n, places.as_mut_ptr());
        }
        let mut touches = [(0, P::default()); FINGERS];
        for (i, t) in touches.iter_mut().enumerate() {
            *t = (names[i], s.point(places[2 * i], places[2 * i + 1]));
        }
        let touches = &touches[..n as usize];
        // The numbers of Native.DOWN, MOVE, UP and CANCEL.
        match (kind, touches.first()) {
            (0, Some(&(id, at))) => s.control.down(id, at, time, &*s.link),
            (1, Some(_)) => s.control.moved(touches, time, &*s.link),
            (2, Some(&(id, at))) => s.control.up(id, at, time, &*s.link),
            (3, _) => s.control.cancel(&*s.link, time),
            _ => {}
        }
    })
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_tick(env: Env, _: jobject, handle: jlong, time: jdouble, out: jfloatArray) -> jint {
    session!(env, handle, out, |s| s.control.tick(time, &*s.link))
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_animate(env: Env, _: jobject, handle: jlong, time: jdouble, out: jfloatArray) -> jint {
    session!(env, handle, out, |s| s.control.animate(time, &*s.link))
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_key(
    env: Env, _: jobject, handle: jlong, code: jint, down: jboolean, out: jfloatArray,
) -> jint {
    session!(env, handle, out, |s| {
        // Windows knows no other keys.
        if (1..=254).contains(&code) {
            s.control.key(code as u16, down != 0, &*s.link);
        }
    })
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_modifier(
    env: Env, _: jobject, handle: jlong, index: jint, time: jdouble, out: jfloatArray,
) -> jint {
    session!(env, handle, out, |s| {
        if (0..4).contains(&index) {
            s.control.modifier(index as usize, time, &*s.link);
        }
    })
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_compose(env: Env, _: jobject, handle: jlong, text: jstring, out: jfloatArray) -> jint {
    session!(env, handle, out, |s| s.control.compose(&string(env, text), &*s.link))
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_commit(env: Env, _: jobject, handle: jlong, text: jstring, out: jfloatArray) -> jint {
    session!(env, handle, out, |s| s.control.commit(&string(env, text), &*s.link))
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_finishComposing(_: Env, _: jobject, handle: jlong) {
    if let Some(s) = Session::at(handle) {
        s.control.finish_composing();
    }
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_erase(env: Env, _: jobject, handle: jlong, characters: jint, out: jfloatArray) -> jint {
    session!(env, handle, out, |s| s.control.erase(characters.max(0) as usize, &*s.link))
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_letGo(env: Env, _: jobject, handle: jlong, time: jdouble, out: jfloatArray) -> jint {
    session!(env, handle, out, |s| s.control.let_go(&*s.link, time))
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_shape(env: Env, _: jobject, handle: jlong) -> jbyteArray {
    let Some(shape) = Session::at(handle).and_then(|s| s.shape.clone()) else { return null_mut() };
    // Windows sends blue first, Android wants red first.
    let mut rgba = shape.bgra.clone();
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let array = java!(env, NewByteArray, rgba.len() as jsize);
    if !array.is_null() {
        java!(env, SetByteArrayRegion, array, 0, rgba.len() as jsize, rgba.as_ptr().cast());
    }
    array
}

#[no_mangle]
unsafe extern "system" fn Java_app_stripes_Native_stats(env: Env, _: jobject, handle: jlong, out: jdoubleArray) {
    if let Some(s) = Session::at(handle) {
        let t = s.link.meter.take();
        let values = [t.fps, t.mbps, t.rtt_ms, t.delay_ms, t.decode_ms, t.on_screen as u8 as f64];
        let n = length(env, out).min(values.len() as i32);
        if n > 0 {
            java!(env, SetDoubleArrayRegion, out, 0, n, values.as_ptr());
        }
    }
}
