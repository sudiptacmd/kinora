//! JNI entry points for `io.github.sudiptacmd.kinora.core.NativeCamera` (see `camera.rs` for the data flow).

use std::cell::RefCell;

use jni::JNIEnv;
use jni::objects::{JByteBuffer, JClass, JIntArray, JString};
use jni::sys::{jint, jlong, jstring};

use crate::camera::{self, Pushed};
use crate::camyuv::SrcPlane;
use crate::jni_api::{guard, with_player};
use crate::player::Player;

fn optional_string(env: &JNIEnv<'_>, value: Option<String>) -> jstring {
    value
        .and_then(|text| env.new_string(text).ok())
        .map_or(std::ptr::null_mut(), JString::into_raw)
}

/// The bytes of a direct `ByteBuffer`, or `None` when it is not direct.
///
/// # Safety
/// The caller keeps the buffer (and its `Image`) alive and does not write to it while the slice is used.
unsafe fn direct_bytes<'a>(env: &JNIEnv<'_>, buffer: &JByteBuffer<'_>) -> Option<&'a [u8]> {
    let address = env.get_direct_buffer_address(buffer).ok()?;
    let capacity = env.get_direct_buffer_capacity(buffer).ok()?;
    if address.is_null() {
        return None;
    }
    // SAFETY: `address` and `capacity` come from the JVM for this direct buffer, so the region is readable for
    // `capacity` bytes; the caller guarantees the buffer outlives the slice.
    Some(unsafe { std::slice::from_raw_parts(address, capacity) })
}

/// One Camera2 frame: three plane buffers with their strides and the clockwise rotation that makes it upright.
/// The planes are copied before this returns, so Kotlin may close the `Image` right after.
/// Returns 0 when no camera is wanted, 1 when the frame was taken, 2 when it was dropped.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativeCamera_nativePush<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    width: jint,
    height: jint,
    y: JByteBuffer<'l>,
    u: JByteBuffer<'l>,
    v: JByteBuffer<'l>,
    y_row_stride: jint,
    uv_row_stride: jint,
    uv_pixel_stride: jint,
    rotation: jint,
) -> jint {
    guard("nativePush", || {
        // Pacing first: a dropped frame costs one lock and no pixel work.
        match camera::frame_due() {
            Pushed::Accepted => {}
            Pushed::NotWanted => return 0,
            Pushed::Skipped => return 2,
        }
        let (Ok(width), Ok(height), Ok(y_row), Ok(uv_row), Ok(uv_pixel), Ok(rotation)) = (
            usize::try_from(width),
            usize::try_from(height),
            usize::try_from(y_row_stride),
            usize::try_from(uv_row_stride),
            usize::try_from(uv_pixel_stride),
            u32::try_from(rotation),
        ) else {
            return 2;
        };
        // SAFETY: the three buffers belong to an `Image` Kotlin keeps open until this call returns, and Camera2 does
        // not write to a frame that has been acquired.
        let (Some(yb), Some(ub), Some(vb)) = (
            unsafe { direct_bytes(&env, &y) },
            unsafe { direct_bytes(&env, &u) },
            unsafe { direct_bytes(&env, &v) },
        ) else {
            return 2;
        };
        let luma = SrcPlane {
            data: yb,
            row_stride: y_row,
            pixel_stride: 1,
        };
        let chroma = |data| SrcPlane {
            data,
            row_stride: uv_row,
            pixel_stride: uv_pixel,
        };
        match camera::push_planes(width, height, luma, chroma(ub), chroma(vb), rotation) {
            Pushed::Accepted => 1,
            Pushed::NotWanted => 0,
            Pushed::Skipped => 2,
        }
    })
}

/// Turn my camera on or off in the room. Returns the reason it could not be turned on, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativeCamera_nativeSet<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    on: jni::sys::jboolean,
) -> jstring {
    let error = with_player(handle, "nativeCamSet", |player: &Player| {
        player.cam_set(on != 0)
    });
    optional_string(&env, error)
}

/// The cameras to stop receiving, as comma separated participant ids (empty = receive all).
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativeCamera_nativeHide<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
    ids: JString<'l>,
) {
    let text = env.get_string(&ids).map(String::from).unwrap_or_default();
    let ids: Vec<u8> = text
        .split(',')
        .filter_map(|id| id.trim().parse().ok())
        .collect();
    with_player(handle, "nativeCamHide", |player: &Player| {
        player.cam_hide(&ids);
    });
}

/// The room's cameras as JSON (see `together/cam.rs`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativeCamera_nativeState<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    handle: jlong,
) -> jstring {
    let json = with_player(handle, "nativeCamState", |player: &Player| {
        Some(player.cam_state())
    });
    optional_string(&env, json)
}

thread_local! {
    static SCRATCH: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
}

/// Draw participant `id`'s newest picture at `width` x `height` into `out` (ARGB ints). Returns the serial of the
/// picture in `out`: `last` when nothing newer exists (`out` untouched), 0 when there is no picture.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_sudiptacmd_kinora_core_NativeCamera_nativeFrame<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    id: jint,
    last: jlong,
    width: jint,
    height: jint,
    out: JIntArray<'l>,
) -> jlong {
    guard("nativeFrame", || {
        let (Ok(id), Ok(last), Ok(w), Ok(h)) = (
            u8::try_from(id),
            u64::try_from(last),
            usize::try_from(width),
            usize::try_from(height),
        ) else {
            return 0;
        };
        // 1280x720 is the largest picture on the wire; a tile never needs more than that.
        let pixels = w.saturating_mul(h);
        if w == 0 || h == 0 || pixels > 1280 * 720 {
            return 0;
        }
        if env
            .get_array_length(&out)
            .map_or(true, |n| (n as usize) < pixels)
        {
            return 0;
        }
        SCRATCH.with(|scratch| {
            let mut scratch = scratch.borrow_mut();
            scratch.resize(pixels, 0);
            let serial = camera::frame_into(id, last, w, h, &mut scratch);
            if serial != 0
                && serial != last
                && env
                    .set_int_array_region(&out, 0, &scratch[..pixels])
                    .is_err()
            {
                return 0;
            }
            serial as jlong
        })
    })
}
