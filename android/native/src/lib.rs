//! Android display and input bridge for the Vitro desktop protocol.

mod device;
mod display;
#[cfg(test)]
mod tests;
mod viewer;

use jni::{
    objects::{JByteArray, JClass, JObject, JString},
    sys::{jboolean, jint, jintArray, JNI_TRUE},
    JNIEnv,
};
use std::panic::{catch_unwind, AssertUnwindSafe};
use viewer::{Bridge, INTERNAL, INVALID_PASSWORD, INVALID_TARGET};
use zeroize::Zeroizing;

static SESSION: Bridge = Bridge::new();

fn credentials(env: &mut JNIEnv<'_>, target: JString<'_>, password: JByteArray<'_>) -> Result<(String, Zeroizing<Vec<u8>>), i32> {
    if password.is_null() {
        return Err(INVALID_PASSWORD);
    }
    let len = env.get_array_length(&password).map_err(|_| INVALID_PASSWORD)? as usize;
    // Clear the Java array on every ordinary exit, including malformed input
    // and unavailable device keys. Never retain the original array in Rust.
    let bytes = if (1..=1024).contains(&len) { env.convert_byte_array(&password).ok().map(Zeroizing::new) } else { None };
    let zeros = [0; 1024];
    for offset in (0..len).step_by(zeros.len()) {
        let chunk = &zeros[..(len - offset).min(zeros.len())];
        env.set_byte_array_region(&password, offset as i32, chunk).map_err(|_| INTERNAL)?;
    }
    let bytes = bytes.ok_or(INVALID_PASSWORD)?;
    if target.is_null() {
        return Err(INVALID_TARGET);
    }
    let target = env.get_string(&target).map_err(|_| INVALID_TARGET)?;
    Ok((String::from(target), bytes))
}

#[no_mangle]
pub extern "system" fn Java_app_vitro_mobile_Bridge_connect(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    target: JString<'_>,
    password: JByteArray<'_>,
) -> jint {
    catch_unwind(AssertUnwindSafe(|| {
        let (target, bytes) = credentials(&mut env, target, password)?;
        Ok(SESSION.connect(&target, bytes))
    }))
    .unwrap_or(Err(INTERNAL))
    .unwrap_or_else(|code| code)
}

#[no_mangle]
pub extern "system" fn Java_app_vitro_mobile_Bridge_connectDevice(
    mut env: JNIEnv<'_>,
    _: JClass<'_>,
    target: JString<'_>,
    password: JByteArray<'_>,
    key: JObject<'_>,
    enroll: jboolean,
) -> jint {
    catch_unwind(AssertUnwindSafe(|| {
        let (target, bytes) = credentials(&mut env, target, password)?;
        let device = device::JavaKey::new(&mut env, key)?;
        Ok(SESSION.connect_with(&target, bytes, move |target, password, active| device.dial(target, password, enroll == JNI_TRUE, active)))
    }))
    .unwrap_or(Err(INTERNAL))
    .unwrap_or_else(|code| code)
}

#[no_mangle]
pub extern "system" fn Java_app_vitro_mobile_Bridge_poll(env: JNIEnv<'_>, _: JClass<'_>) -> jintArray {
    catch_unwind(AssertUnwindSafe(|| {
        let update = catch_unwind(|| SESSION.poll()).unwrap_or_else(|_| Some(vec![INTERNAL]));
        let Some(pixels) = update else { return std::ptr::null_mut() };
        let Ok(array) = env.new_int_array(pixels.len() as i32) else { return std::ptr::null_mut() };
        if env.set_int_array_region(&array, 0, &pixels).is_err() {
            return std::ptr::null_mut();
        }
        array.into_raw()
    }))
    .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_app_vitro_mobile_Bridge_send(mut env: JNIEnv<'_>, _: JClass<'_>, kind: jint, a: jint, b: jint, text: JString<'_>) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let text = if kind == 4 && !text.is_null() {
            let Ok(text) = env.get_string(&text) else { return };
            String::from(text)
        } else {
            String::new()
        };
        if let Some(msg) = viewer::input(kind, a, b, text) {
            SESSION.send(msg);
        }
    }));
}

#[no_mangle]
pub extern "system" fn Java_app_vitro_mobile_Bridge_close(_: JNIEnv<'_>, _: JClass<'_>) {
    let _ = catch_unwind(|| SESSION.close());
}
