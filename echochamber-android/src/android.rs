//! JNI bridge from the shared Rust app to `dev.echochamber.AndroidHost`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

use jni_sys::{JNI_FALSE, JNI_OK, JNIEnv, JavaVM, jint, jobject, jstring, jvalue};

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
