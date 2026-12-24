//! JNI bridge from the shared Rust app to `dev.echochamber.AndroidHost`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

use jni_sys::{
    JNI_FALSE, JNI_OK, JNIEnv, JavaVM, jbyte, jbyteArray, jclass, jint, jobject, jstring, jvalue,
};

static JAVA_VM: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

pub fn install_java_vm(vm: *mut c_void) {
    JAVA_VM.store(vm, Ordering::Release);
}

fn with_env<R>(f: impl FnOnce(*mut JNIEnv) -> R) -> Option<R> {
    let vm_raw = JAVA_VM.load(Ordering::Acquire);
    if vm_raw.is_null() {
        return None;
    }
    let vm = vm_raw.cast::<JavaVM>();
    unsafe {
        let get_env = (**vm).GetEnv?;
        let mut env_ptr: *mut c_void = ptr::null_mut();
        let mut status = get_env(vm, &mut env_ptr, jni_sys::JNI_VERSION_1_6);
        let mut attached = false;
        if status == jni_sys::JNI_EDETACHED {
            let attach = (**vm).AttachCurrentThreadAsDaemon?;
            status = attach(vm, &mut env_ptr, ptr::null_mut());
            attached = status == JNI_OK;
        }
        if status != JNI_OK || env_ptr.is_null() {
            return None;
        }
        let result = f(env_ptr.cast::<JNIEnv>());
        if attached && let Some(detach) = (**vm).DetachCurrentThread {
            let _ = detach(vm);
        }
        Some(result)
    }
}

pub fn open_file(path: &str, mime: &str) -> Result<(), String> {
    if path.contains('\0') || mime.contains('\0') {
        return Err("path or MIME type contains NUL".to_owned());
    }
    with_env(|env| unsafe { open_file_jni(env, path, mime) })
        .unwrap_or_else(|| Err("Android JNI unavailable".to_owned()))
}

pub fn scan_pair() -> Result<(), String> {
    with_env(|env| unsafe { scan_pair_jni(env) })
        .unwrap_or_else(|| Err("Android JNI unavailable".to_owned()))
}

pub fn notify(title: &str, body: &str) -> Result<(), String> {
    if title.contains('\0') || body.contains('\0') {
        return Err("notification contains NUL".to_owned());
    }
    with_env(|env| unsafe { notify_jni(env, title, body) })
        .unwrap_or_else(|| Err("Android JNI unavailable".to_owned()))
}

unsafe fn notify_jni(env: *mut JNIEnv, title: &str, body: &str) -> Result<(), String> {
    unsafe {
        let Some(find_class) = (**env).FindClass else {
            return Err("Android JNI FindClass unavailable".to_owned());
        };
        let class = find_class(env, c"dev/echochamber/AndroidHost".as_ptr());
        if class.is_null() || clear_exception(env) {
            return Err("Android host class not found".to_owned());
        }
        let Some(get_static_method) = (**env).GetStaticMethodID else {
            delete_local(env, class);
            return Err("Android JNI GetStaticMethodID unavailable".to_owned());
        };
        let method = get_static_method(
            env,
            class,
            c"notify".as_ptr(),
            c"(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;".as_ptr(),
        );
        if method.is_null() || clear_exception(env) {
            delete_local(env, class);
            return Err("Android host notify method not found".to_owned());
        }
        let Some(jtitle) = new_java_string(env, title) else {
            delete_local(env, class);
            return Err("Could not pass notification title to Android host".to_owned());
        };
        let Some(jbody) = new_java_string(env, body) else {
            delete_local(env, jtitle);
            delete_local(env, class);
            return Err("Could not pass notification body to Android host".to_owned());
        };
        let Some(call) = (**env).CallStaticObjectMethodA else {
            delete_local(env, jbody);
            delete_local(env, jtitle);
            delete_local(env, class);
            return Err("Android JNI CallStaticObjectMethodA unavailable".to_owned());
        };
        let args = [jvalue { l: jtitle }, jvalue { l: jbody }];
        let result = call(env, class, method, args.as_ptr());
        let error = if clear_exception(env) {
            Some("Android notification host threw an exception".to_owned())
        } else if result.is_null() {
            None
        } else {
            Some(
                jstring_to_string(env, result)
                    .filter(|message| !message.is_empty())
                    .unwrap_or_else(|| "Android notification failed".to_owned()),
            )
        };
        delete_local(env, result);
        delete_local(env, jbody);
        delete_local(env, jtitle);
        delete_local(env, class);
        match error {
            Some(message) => Err(message),
            None => Ok(()),
        }
    }
}

unsafe fn scan_pair_jni(env: *mut JNIEnv) -> Result<(), String> {
    unsafe {
        let Some(find_class) = (**env).FindClass else {
            return Err("Android JNI FindClass unavailable".to_owned());
        };
        let class = find_class(env, c"dev/echochamber/AndroidHost".as_ptr());
        if class.is_null() || clear_exception(env) {
            return Err("Android host class not found".to_owned());
        }
        let Some(get_static_method) = (**env).GetStaticMethodID else {
            delete_local(env, class);
            return Err("Android JNI GetStaticMethodID unavailable".to_owned());
        };
        let method = get_static_method(
            env,
            class,
            c"startPairScanner".as_ptr(),
            c"()Ljava/lang/String;".as_ptr(),
        );
        if method.is_null() || clear_exception(env) {
            delete_local(env, class);
            return Err("Android host startPairScanner method not found".to_owned());
        }
        let Some(call) = (**env).CallStaticObjectMethodA else {
            delete_local(env, class);
            return Err("Android JNI CallStaticObjectMethodA unavailable".to_owned());
        };
        let result = call(env, class, method, ptr::null());
        let error = if clear_exception(env) {
            Some("Android pairing scanner threw an exception".to_owned())
        } else if result.is_null() {
            None
        } else {
            Some(
                jstring_to_string(env, result)
                    .filter(|message| !message.is_empty())
                    .unwrap_or_else(|| "Could not start the pairing scanner".to_owned()),
            )
        };
        delete_local(env, result);
        delete_local(env, class);
        match error {
            Some(message) => Err(message),
            None => Ok(()),
        }
    }
}

/// Native decoder called by `AndroidHost.decodeQrFrame` with NV21 luma bytes.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_echochamber_AndroidHost_decodeQrFrame(
    env: *mut JNIEnv,
    _class: jclass,
    data: jbyteArray,
    width: jint,
    height: jint,
) -> jstring {
    unsafe {
        if env.is_null() || data.is_null() || width <= 0 || height <= 0 {
            return ptr::null_mut();
        }
        let Some(luma) = read_byte_array(env, data) else {
            return ptr::null_mut();
        };
        let (Ok(width), Ok(height)) = (usize::try_from(width), usize::try_from(height)) else {
            return ptr::null_mut();
        };
        let Some(payload) = echochamber_app::decode_pair_qr_luma(width, height, &luma) else {
            return ptr::null_mut();
        };
        new_java_string(env, &payload).unwrap_or(ptr::null_mut())
    }
}

/// Native callback invoked by `AndroidHost` when scanning succeeds, fails, or is cancelled.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_echochamber_AndroidHost_nativePairScanFinished(
    env: *mut JNIEnv,
    _class: jclass,
    payload: jstring,
    error: jstring,
) {
    unsafe {
        if env.is_null() {
            return;
        }
        let outcome = if !error.is_null() {
            match jstring_to_string(env, error) {
                Some(message) if !message.is_empty() => {
                    echochamber_app::PairScanOutcome::Error(message)
                }
                _ => echochamber_app::PairScanOutcome::Error("Pairing scanner failed".to_owned()),
            }
        } else if !payload.is_null() {
            match jstring_to_string(env, payload) {
                Some(value) => echochamber_app::PairScanOutcome::Payload(value),
                None => echochamber_app::PairScanOutcome::Error(
                    "Could not read the pairing QR code".to_owned(),
                ),
            }
        } else {
            echochamber_app::PairScanOutcome::Cancelled
        };
        echochamber_app::deliver_pair_scan_outcome(outcome);
    }
}

unsafe fn read_byte_array(env: *mut JNIEnv, array: jbyteArray) -> Option<Vec<u8>> {
    unsafe {
        let len = (**env).GetArrayLength?(env, array);
        if len <= 0 {
            return Some(Vec::new());
        }
        let get_region = (**env).GetByteArrayRegion?;
        let mut buf = vec![0u8; len as usize];
        get_region(env, array, 0, len, buf.as_mut_ptr().cast::<jbyte>());
        if clear_exception(env) {
            return None;
        }
        Some(buf)
    }
}

unsafe fn open_file_jni(env: *mut JNIEnv, path: &str, mime: &str) -> Result<(), String> {
    unsafe {
        let Some(find_class) = (**env).FindClass else {
            return Err("Android JNI FindClass unavailable".to_owned());
        };
        let class = find_class(env, c"dev/echochamber/AndroidHost".as_ptr());
        if class.is_null() || clear_exception(env) {
            return Err("Android host class not found".to_owned());
        }
        let Some(get_static_method) = (**env).GetStaticMethodID else {
            delete_local(env, class);
            return Err("Android JNI GetStaticMethodID unavailable".to_owned());
        };
        let method = get_static_method(
            env,
            class,
            c"openFile".as_ptr(),
            c"(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;".as_ptr(),
        );
        if method.is_null() || clear_exception(env) {
            delete_local(env, class);
            return Err("Android host openFile method not found".to_owned());
        }
        let Some(jpath) = new_java_string(env, path) else {
            delete_local(env, class);
            return Err("Could not pass path to Android host".to_owned());
        };
        let Some(jmime) = new_java_string(env, mime) else {
            delete_local(env, jpath);
            delete_local(env, class);
            return Err("Could not pass MIME type to Android host".to_owned());
        };
        let Some(call) = (**env).CallStaticObjectMethodA else {
            delete_local(env, jmime);
            delete_local(env, jpath);
            delete_local(env, class);
            return Err("Android JNI CallStaticObjectMethodA unavailable".to_owned());
        };
        let args = [jvalue { l: jpath }, jvalue { l: jmime }];
        let result = call(env, class, method, args.as_ptr());
        let error = if clear_exception(env) {
            Some("Android file opener threw an exception".to_owned())
        } else if result.is_null() {
            None
        } else {
            Some(
                jstring_to_string(env, result)
                    .filter(|message| !message.is_empty())
                    .unwrap_or_else(|| "Android file opener failed".to_owned()),
            )
        };
        delete_local(env, result);
        delete_local(env, jmime);
        delete_local(env, jpath);
        delete_local(env, class);
        match error {
            Some(message) => Err(message),
            None => Ok(()),
        }
    }
}

unsafe fn new_java_string(env: *mut JNIEnv, value: &str) -> Option<jstring> {
    unsafe {
        let Some(new_string) = (**env).NewString else {
            return None;
        };
        let units: Vec<u16> = value.encode_utf16().collect();
        let len = jint::try_from(units.len()).ok()?;
        let string = new_string(env, units.as_ptr(), len);
        if string.is_null() || clear_exception(env) {
            delete_local(env, string);
            return None;
        }
        Some(string)
    }
}

unsafe fn jstring_to_string(env: *mut JNIEnv, string: jstring) -> Option<String> {
    unsafe {
        let len = (**env).GetStringLength?(env, string);
        if len <= 0 {
            return Some(String::new());
        }
        let chars = (**env).GetStringChars?(env, string, ptr::null_mut());
        if chars.is_null() {
            clear_exception(env);
            return None;
        }
        let slice = std::slice::from_raw_parts(chars, len as usize);
        let out = String::from_utf16_lossy(slice);
        if let Some(release) = (**env).ReleaseStringChars {
            release(env, string, chars);
        }
        Some(out)
    }
}

unsafe fn clear_exception(env: *mut JNIEnv) -> bool {
    unsafe {
        let Some(check) = (**env).ExceptionCheck else {
            return false;
        };
        if check(env) == JNI_FALSE {
            return false;
        }
        if let Some(clear) = (**env).ExceptionClear {
            clear(env);
        }
        true
    }
}

unsafe fn delete_local(env: *mut JNIEnv, object: jobject) {
    if object.is_null() {
        return;
    }
    unsafe {
        if let Some(delete) = (**env).DeleteLocalRef {
            delete(env, object);
        }
    }
}
