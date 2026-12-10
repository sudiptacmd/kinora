//! JNI entry points for `io.github.sudiptacmd.kinora.core.NativePlayer`.
//!
//! A player handle is a leaked `Arc<Player>` pointer carried as a `jlong`. Every entry point catches panics so
//! a Rust bug can never unwind into the JVM.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use jni::JNIEnv;
use jni::objects::{JClass, JLongArray, JObject, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use ndk::native_window::NativeWindow;

use crate::player::Player;

unsafe extern "C" {
    /// libavcodec: tell FFmpeg which JavaVM to use for MediaCodec.
    fn av_jni_set_java_vm(vm: *mut std::ffi::c_void, log_ctx: *mut std::ffi::c_void) -> i32;
}

pub(crate) fn guard<T: Default>(what: &str, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        tracing::error!("panic in {what}");
        T::default()
    })
}

/// Borrow the player behind `handle` without taking ownership.
pub(crate) fn with_player<T: Default>(
    handle: jlong,
    what: &str,
    f: impl FnOnce(&Player) -> T,
) -> T {
    if handle == 0 {
        return T::default();
    }
    guard(what, || {
        // SAFETY: `handle` came from `Arc::into_raw` in `nativeCreate` and is only released by `nativeDestroy`,
        // which Kotlin calls once, after the last use of the handle.
        let player = unsafe { &*(handle as *const Player) };
        f(player)
    })
}

/// Called by the Android runtime when the library is loaded.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeInit<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    context: JObject<'l>,
) {
    guard("nativeInit", || {
        crate::logging::init();
        let Ok(vm) = env.get_java_vm() else {
            return;
        };
        // SAFETY: FFmpeg keeps the VM pointer for its MediaCodec wrappers; it stays valid for the process life.
        unsafe {
            av_jni_set_java_vm(vm.get_java_vm_pointer().cast(), std::ptr::null_mut());
        }
        let Ok(global) = env.new_global_ref(&context) else {
            return;
        };
        // SAFETY: the VM pointer is valid for the life of the process, and the global reference to the
        // application context is intentionally leaked so the pointer stays valid for the audio backend.
        unsafe {
            ndk_context::initialize_android_context(
                vm.get_java_vm_pointer().cast(),
                global.as_obj().as_raw().cast(),
            );
        }
        std::mem::forget(global);
        tracing::info!("kinora-android initialised");
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeCreate<'l>(
    _env: JNIEnv<'l>,
    _class: JClass<'l>,
) -> jlong {
    guard("nativeCreate", || {
        crate::logging::init();
        Arc::into_raw(Player::new()) as jlong
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeDestroy<'l>(
    _env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    guard("nativeDestroy", || {
        // SAFETY: balances the `Arc::into_raw` in `nativeCreate`; Kotlin never uses the handle afterwards.
        let player = unsafe { Arc::from_raw(handle as *const Player) };
        player.set_window(None);
        player.close();
        drop(player);
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeSetSurface<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    surface: JObject<'l>,
) {
    with_player(handle, "nativeSetSurface", |player| {
        let window = if surface.as_raw().is_null() {
            None
        } else {
            // SAFETY: `env` and `surface` are valid for this call; `from_surface` takes its own reference.
            unsafe { NativeWindow::from_surface(env.get_raw(), surface.as_raw()) }
        };
        player.set_window(window);
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeOpen<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    path: JString<'l>,
) {
    let Ok(path) = env.get_string(&path).map(String::from) else {
        return;
    };
    with_player(handle, "nativeOpen", |player| player.open(&path));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeCommand<'l>(
    _env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    code: jint,
    arg: jlong,
) {
    with_player(handle, "nativeCommand", |player| player.command(code, arg));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeSnapshot<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    out: JLongArray<'l>,
) {
    with_player(handle, "nativeSnapshot", |player| {
        let mut values = [0i64; 9];
        player.snapshot(&mut values);
        let _ = env.set_long_array_region(&out, 0, &values);
    });
}

fn optional_string(env: &JNIEnv<'_>, value: Option<String>) -> jstring {
    value
        .and_then(|text| env.new_string(text).ok())
        .map_or(std::ptr::null_mut(), JString::into_raw)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeTakeInfo<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
) -> jstring {
    let json = with_player(handle, "nativeTakeInfo", Player::take_info_json);
    optional_string(&env, json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeTakeError<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
) -> jstring {
    let error = with_player(handle, "nativeTakeError", Player::take_error);
    optional_string(&env, error)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeSetVisible<'l>(
    _env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    visible: jboolean,
) {
    with_player(handle, "nativeSetVisible", |player| {
        player.set_visible(visible != 0);
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativePollSubtitles<
    'l,
>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
) -> jstring {
    let json = with_player(handle, "nativePollSubtitles", Player::poll_subtitles);
    optional_string(&env, json)
}

/// Parse an external subtitle file (a `/proc/self/fd/N` path or any readable path).
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeParseSubtitles<
    'l,
>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    path: JString<'l>,
    extension: JString<'l>,
) -> jstring {
    let path = env.get_string(&path).map(String::from).ok();
    let extension = env.get_string(&extension).map(String::from).ok();
    let json = guard("nativeParseSubtitles", || {
        let bytes = std::fs::read(path?).ok()?;
        crate::subs::file_json(&bytes, extension.as_deref())
    });
    optional_string(&env, json)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeTogetherHost<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    path: JString<'l>,
    duration_us: jlong,
) {
    let Ok(path) = env.get_string(&path).map(String::from) else {
        return;
    };
    with_player(handle, "nativeTogetherHost", |player| {
        player.together_host(&path, duration_us);
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeTogetherJoin<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    ticket: JString<'l>,
    local: JString<'l>,
) {
    let Ok(ticket) = env.get_string(&ticket).map(String::from) else {
        return;
    };
    let local = if local.as_raw().is_null() {
        None
    } else {
        env.get_string(&local).map(String::from).ok()
    };
    with_player(handle, "nativeTogetherJoin", |player| {
        player.together_join(&ticket, local);
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeTogetherAct<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    operation: jint,
    text: JString<'l>,
) {
    let text = if text.as_raw().is_null() {
        String::new()
    } else {
        env.get_string(&text).map(String::from).unwrap_or_default()
    };
    with_player(handle, "nativeTogetherAct", |player| {
        player.together_act(operation, &text);
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeTogetherPoll<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
) -> jstring {
    let json = with_player(handle, "nativeTogetherPoll", Player::together_poll);
    optional_string(&env, json)
}

/// Where Watch Together keeps its prefetch cache (the app's cache directory).
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativePlayer_nativeTogetherSetCacheDir<
    'l,
>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    dir: JString<'l>,
) {
    let Ok(dir) = env.get_string(&dir).map(String::from) else {
        return;
    };
    guard("nativeTogetherSetCacheDir", || {
        kinora_together::prefetch::set_cache_dir(std::path::PathBuf::from(dir));
    });
}
