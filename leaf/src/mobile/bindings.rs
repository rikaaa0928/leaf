#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(dead_code)]

#[cfg(any(target_os = "ios", target_os = "macos"))]
pub const ASL_LEVEL_NOTICE: u32 = 5;

#[cfg(any(target_os = "ios", target_os = "macos"))]
extern "C" {
    pub fn asl_log(
        client: *mut std::ffi::c_void,
        msg: *mut std::ffi::c_void,
        level: std::os::raw::c_int,
        format: *const std::os::raw::c_char,
        ...
    ) -> std::os::raw::c_int;
}

#[cfg(target_os = "android")]
pub const android_LogPriority_ANDROID_LOG_VERBOSE: u32 = 2;

#[cfg(target_os = "android")]
#[link(name = "log")]
extern "C" {
    pub fn __android_log_print(
        prio: std::os::raw::c_int,
        tag: *const std::os::raw::c_char,
        fmt: *const std::os::raw::c_char,
        ...
    ) -> std::os::raw::c_int;
}
