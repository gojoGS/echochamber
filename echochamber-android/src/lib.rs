//! Native Android entry point for EchoChamber.

#[cfg(target_os = "android")]
mod android;

pub fn start() {
    #[cfg(target_os = "android")]
    echochamber_app::set_file_open_handler(android::open_file);
    echochamber_app::run_mobile();
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn JNI_OnLoad(
    vm: *mut std::ffi::c_void,
    _reserved: *mut std::ffi::c_void,
) -> i32 {
    unsafe {
        android::install_java_vm(vm);
        rune::__android::jni_on_load(vm, start)
    }
}
