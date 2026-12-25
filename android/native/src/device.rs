//! A dial owns a global reference to the Java key holder. Only the public
//! point and a signature cross JNI. The key material stays with the provider.

use crate::viewer::DEVICE_UNAVAILABLE;
use jni::{
    objects::{GlobalRef, JByteArray, JObject, JValue},
    JNIEnv, JavaVM,
};
use std::io;
use vitro_core::{
    client::{self, ConnectError},
    code::Target,
    session::Conn,
};

pub(crate) struct JavaKey {
    vm: JavaVM,
    key: GlobalRef,
}

impl JavaKey {
    pub fn new(env: &mut JNIEnv<'_>, key: JObject<'_>) -> Result<Self, i32> {
        if key.is_null() {
            return Err(DEVICE_UNAVAILABLE);
        }
        let vm = env.get_java_vm().map_err(|_| DEVICE_UNAVAILABLE)?;
        let key = env.new_global_ref(key).map_err(|_| DEVICE_UNAVAILABLE)?;
        Ok(Self { vm, key })
    }

    pub fn dial(self, target: &Target, password: &str, enroll: bool, active: &dyn Fn() -> bool) -> Result<Conn, ConnectError> {
        let mut env = self.vm.attach_current_thread().map_err(|_| ConnectError::DeviceUnavailable)?;
        // Drop the global reference while still attached, even on error.
        let key = self.key;
        if !active() {
            return Err(ConnectError::DeviceUnavailable);
        }
        let public = read_key(&mut env, &key).map_err(|_| ConnectError::DeviceUnavailable)?;
        if !active() {
            return Err(ConnectError::DeviceUnavailable);
        }
        client::connect_device(target, password, &public, enroll, &mut |challenge| sign(&mut env, &key, challenge, active))
    }
}

fn unavailable() -> io::Error {
    io::Error::other("device key unavailable")
}

// A provider may throw, e.g. when its key has just been revoked. The error
// belongs to this dial and must not remain pending on the attached thread.
fn java<T>(env: &JNIEnv<'_>, result: jni::errors::Result<T>) -> io::Result<T> {
    result.map_err(|_| {
        let _ = env.exception_clear();
        unavailable()
    })
}

fn read_key(env: &mut JNIEnv<'_>, key: &GlobalRef) -> io::Result<[u8; 65]> {
    let result = env.call_method(key.as_obj(), "publicKey", "()[B", &[]).and_then(|v| v.l());
    let array = JByteArray::from(java(env, result)?);
    if array.is_null() || java(env, env.get_array_length(&array))? != 65 {
        return Err(unavailable());
    }
    let bytes = java(env, env.convert_byte_array(array))?;
    if bytes.first() != Some(&4) {
        return Err(unavailable());
    }
    bytes.try_into().map_err(|_| unavailable())
}

fn sign(env: &mut JNIEnv<'_>, key: &GlobalRef, challenge: &[u8; 32], active: &dyn Fn() -> bool) -> io::Result<Vec<u8>> {
    let data = java(env, env.byte_array_from_slice(challenge))?;
    if !active() {
        return Err(unavailable());
    }
    let result = env.call_method(key.as_obj(), "sign", "([B)[B", &[JValue::Object(&data)]).and_then(|v| v.l());
    let array = JByteArray::from(java(env, result)?);
    // Never submit a signature after cancellation, even if a provider was
    // already signing at the time close() was requested.
    if !active() || array.is_null() || !(8..=72).contains(&java(env, env.get_array_length(&array))?) {
        return Err(unavailable());
    }
    java(env, env.convert_byte_array(array))
}
