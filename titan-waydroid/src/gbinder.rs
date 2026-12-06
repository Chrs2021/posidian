//! The few calls of libgbinder (C; userspace/third_party/libgbinder, built by
//! userspace/debian/build-waydroid.sh) that Waydroid's session uses: a service manager on the
//! container's binder, local objects Android calls (services), and clients of Android's.
//! Incoming transactions are dispatched by GLib's default main context: run_main_loop() on one
//! thread runs it.

#![allow(non_camel_case_types)]

use std::{
    ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void},
    ptr,
};

#[repr(C)]
pub struct GBinderServiceManager {
    _p: [u8; 0],
}
#[repr(C)]
pub struct GBinderLocalObject {
    _p: [u8; 0],
}
#[repr(C)]
pub struct GBinderRemoteObject {
    _p: [u8; 0],
}
#[repr(C)]
pub struct GBinderRemoteRequest {
    _p: [u8; 0],
}
#[repr(C)]
pub struct GBinderRemoteReply {
    _p: [u8; 0],
}
#[repr(C)]
pub struct GBinderLocalReply {
    _p: [u8; 0],
}
#[repr(C)]
pub struct GBinderLocalRequest {
    _p: [u8; 0],
}
#[repr(C)]
pub struct GBinderClient {
    _p: [u8; 0],
}
#[repr(C)]
pub struct GMainLoop {
    _p: [u8; 0],
}
/// GBinderWriter: opaque, four pointers on the stack
#[repr(C)]
pub struct GBinderWriter {
    d: [*const c_void; 4],
}
/// GBINDER_STABILITY_VINTF: what Android requires of a HAL's objects (the radio's, ril.rs)
pub const STABILITY_VINTF: c_int = 0x3f;
/// AIDL's meta transactions (IBinder::LAST_CALL_TRANSACTION - 1, - 2)
pub const GET_INTERFACE_VERSION: u32 = 0x00ff_fffe;
pub const GET_INTERFACE_HASH: u32 = 0x00ff_fffd;

/// GBinderReader: opaque, six pointers on the stack
#[repr(C)]
pub struct GBinderReader {
    d: [*const c_void; 6],
}

pub type TransactFn = unsafe extern "C" fn(
    obj: *mut GBinderLocalObject,
    req: *mut GBinderRemoteRequest,
    code: c_uint,
    flags: c_uint,
    status: *mut c_int,
    user: *mut c_void,
) -> *mut GBinderLocalReply;
pub type PresenceFn = unsafe extern "C" fn(sm: *mut GBinderServiceManager, user: *mut c_void);

#[link(name = "gbinder")]
unsafe extern "C" {
    fn gbinder_servicemanager_new2(dev: *const c_char, sm: *const c_char, rpc: *const c_char) -> *mut GBinderServiceManager;
    fn gbinder_servicemanager_new_local_object(
        sm: *mut GBinderServiceManager,
        iface: *const c_char,
        handler: TransactFn,
        user: *mut c_void,
    ) -> *mut GBinderLocalObject;
    fn gbinder_servicemanager_add_service_sync(sm: *mut GBinderServiceManager, name: *const c_char, obj: *mut GBinderLocalObject) -> c_int;
    fn gbinder_servicemanager_add_presence_handler(sm: *mut GBinderServiceManager, f: PresenceFn, user: *mut c_void) -> c_ulong;
    fn gbinder_servicemanager_is_present(sm: *mut GBinderServiceManager) -> c_int;
    fn gbinder_servicemanager_get_service_sync(sm: *mut GBinderServiceManager, name: *const c_char, status: *mut c_int) -> *mut GBinderRemoteObject;
    fn gbinder_remote_request_init_reader(req: *mut GBinderRemoteRequest, reader: *mut GBinderReader);
    fn gbinder_reader_read_int32(r: *mut GBinderReader, v: *mut i32) -> c_int;
    fn gbinder_reader_read_bool(r: *mut GBinderReader, v: *mut c_int) -> c_int;
    fn gbinder_reader_read_string16(r: *mut GBinderReader) -> *mut c_char;
    fn gbinder_reader_read_object(r: *mut GBinderReader) -> *mut GBinderRemoteObject;
    fn gbinder_reader_read_byte_array(r: *mut GBinderReader, len: *mut usize) -> *const c_void;
    fn gbinder_local_object_new_reply(obj: *mut GBinderLocalObject) -> *mut GBinderLocalReply;
    fn gbinder_local_reply_append_int32(reply: *mut GBinderLocalReply, v: u32) -> *mut GBinderLocalReply;
    fn gbinder_client_new(remote: *mut GBinderRemoteObject, iface: *const c_char) -> *mut GBinderClient;
    fn gbinder_client_unref(c: *mut GBinderClient);
    fn gbinder_client_new_request(c: *mut GBinderClient) -> *mut GBinderLocalRequest;
    fn gbinder_local_request_append_string16(r: *mut GBinderLocalRequest, s: *const c_char) -> *mut GBinderLocalRequest;
    fn gbinder_local_request_append_int32(r: *mut GBinderLocalRequest, v: u32) -> *mut GBinderLocalRequest;
    fn gbinder_local_request_unref(r: *mut GBinderLocalRequest);
    fn gbinder_client_transact_sync_reply(c: *mut GBinderClient, code: u32, req: *mut GBinderLocalRequest, status: *mut c_int) -> *mut GBinderRemoteReply;
    fn gbinder_remote_reply_init_reader(reply: *mut GBinderRemoteReply, reader: *mut GBinderReader);
    fn gbinder_remote_reply_unref(reply: *mut GBinderRemoteReply);
    fn gbinder_remote_object_unref(o: *mut GBinderRemoteObject);
    fn gbinder_local_object_set_stability(obj: *mut GBinderLocalObject, stability: c_int);
    fn gbinder_local_request_init_writer(r: *mut GBinderLocalRequest, w: *mut GBinderWriter);
    fn gbinder_local_reply_init_writer(r: *mut GBinderLocalReply, w: *mut GBinderWriter);
    fn gbinder_writer_append_bytes(w: *mut GBinderWriter, data: *const c_void, size: usize);
    fn gbinder_client_transact_sync_oneway(c: *mut GBinderClient, code: u32, req: *mut GBinderLocalRequest) -> c_int;
}

#[link(name = "glib-2.0")]
unsafe extern "C" {
    fn g_main_loop_new(ctx: *mut c_void, running: c_int) -> *mut GMainLoop;
    fn g_main_loop_run(l: *mut GMainLoop);
    fn g_free(p: *mut c_void);
}

fn cs(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

/// GLib's default main loop, forever (libgbinder's transactions and presence callbacks)
pub fn run_main_loop() {
    unsafe {
        let l = g_main_loop_new(ptr::null_mut(), 0);
        g_main_loop_run(l);
    }
}

/// A transaction's arguments, read in order
pub struct Reader(GBinderReader);

impl Reader {
    /// # Safety
    /// `req` is the request a transaction callback was given
    pub unsafe fn of_request(req: *mut GBinderRemoteRequest) -> Reader {
        let mut r = Reader(GBinderReader { d: [ptr::null(); 6] });
        unsafe { gbinder_remote_request_init_reader(req, &mut r.0) };
        r
    }

    pub fn i32(&mut self) -> Option<i32> {
        let mut v = 0;
        (unsafe { gbinder_reader_read_int32(&mut self.0, &mut v) } != 0).then_some(v)
    }

    pub fn bool(&mut self) -> Option<bool> {
        let mut v = 0;
        (unsafe { gbinder_reader_read_bool(&mut self.0, &mut v) } != 0).then_some(v != 0)
    }

    /// a String16 as UTF-8 (None for a null string)
    pub fn string16(&mut self) -> Option<String> {
        unsafe {
            let p = gbinder_reader_read_string16(&mut self.0);
            if p.is_null() {
                return None;
            }
            let s = CStr::from_ptr(p).to_string_lossy().to_string();
            g_free(p as *mut c_void);
            Some(s)
        }
    }

    pub fn bytes(&mut self) -> Vec<u8> {
        let mut len = 0usize;
        unsafe {
            let p = gbinder_reader_read_byte_array(&mut self.0, &mut len);
            if p.is_null() { Vec::new() } else { std::slice::from_raw_parts(p as *const u8, len).to_vec() }
        }
    }

    /// a binder object passed in (a callback's), as a client of `iface`
    pub fn client(&mut self, iface: &str) -> Option<Client> {
        unsafe {
            let o = gbinder_reader_read_object(&mut self.0);
            if o.is_null() {
                return None;
            }
            let c = gbinder_client_new(o, cs(iface).as_ptr());
            gbinder_remote_object_unref(o);
            (!c.is_null()).then_some(Client(c))
        }
    }

    /// a binder object passed in (a callback's), released at once: not kept
    pub fn skip_object(&mut self) {
        unsafe {
            let o = gbinder_reader_read_object(&mut self.0);
            if !o.is_null() {
                gbinder_remote_object_unref(o);
            }
        }
    }
}

/// A reply with status 0 (no exception) and then int32s
///
/// # Safety
/// `obj` is the local object a transaction callback was given
pub unsafe fn reply_ok(obj: *mut GBinderLocalObject, ints: &[i32]) -> *mut GBinderLocalReply {
    unsafe {
        let r = gbinder_local_object_new_reply(obj);
        gbinder_local_reply_append_int32(r, 0);
        for i in ints {
            gbinder_local_reply_append_int32(r, *i as u32);
        }
        r
    }
}

/// A reply of raw parcel data (`data` already holds the status and what follows)
///
/// # Safety
/// `obj` is the local object a transaction callback was given
pub unsafe fn reply_raw(obj: *mut GBinderLocalObject, data: &[u8]) -> *mut GBinderLocalReply {
    unsafe {
        let r = gbinder_local_object_new_reply(obj);
        let mut w = GBinderWriter { d: [ptr::null(); 4] };
        gbinder_local_reply_init_writer(r, &mut w);
        gbinder_writer_append_bytes(&mut w, data.as_ptr() as *const c_void, data.len());
        r
    }
}

/// # Safety
/// `obj` is a local object of this process's
pub unsafe fn set_vintf(obj: *mut GBinderLocalObject) {
    unsafe { gbinder_local_object_set_stability(obj, STABILITY_VINTF) }
}

pub struct ServiceManager(*mut GBinderServiceManager);

// libgbinder's objects are reference counted and safe to use across threads
unsafe impl Send for ServiceManager {}

impl ServiceManager {
    pub fn new(dev: &str, sm_protocol: &str, rpc_protocol: &str) -> Option<ServiceManager> {
        let p = unsafe { gbinder_servicemanager_new2(cs(dev).as_ptr(), cs(sm_protocol).as_ptr(), cs(rpc_protocol).as_ptr()) };
        (!p.is_null()).then_some(ServiceManager(p))
    }

    pub fn is_present(&self) -> bool {
        unsafe { gbinder_servicemanager_is_present(self.0) != 0 }
    }

    /// a local object answering `iface` through `handler` (with `user`)
    pub fn local_object(&self, iface: &str, handler: TransactFn, user: *mut c_void) -> *mut GBinderLocalObject {
        unsafe { gbinder_servicemanager_new_local_object(self.0, cs(iface).as_ptr(), handler, user) }
    }

    /// 0 when added
    pub fn add_service(&self, name: &str, obj: *mut GBinderLocalObject) -> i32 {
        unsafe { gbinder_servicemanager_add_service_sync(self.0, cs(name).as_ptr(), obj) }
    }

    pub fn on_presence(&self, f: PresenceFn, user: *mut c_void) -> u64 {
        unsafe { gbinder_servicemanager_add_presence_handler(self.0, f, user) as u64 }
    }

    pub fn raw(&self) -> *mut GBinderServiceManager {
        self.0
    }

    /// a client of Android's service `name`
    pub fn client(&self, name: &str, iface: &str) -> Option<Client> {
        let mut status = 0;
        let o = unsafe { gbinder_servicemanager_get_service_sync(self.0, cs(name).as_ptr(), &mut status) };
        if o.is_null() {
            return None;
        }
        let c = unsafe { gbinder_client_new(o, cs(iface).as_ptr()) };
        (!c.is_null()).then_some(Client(c))
    }
}

/// an argument of a call to Android
pub enum Arg<'a> {
    Str(&'a str),
    Int(i32),
}

pub struct Client(*mut GBinderClient);

unsafe impl Send for Client {}

impl Drop for Client {
    fn drop(&mut self) {
        unsafe { gbinder_client_unref(self.0) }
    }
}

impl Client {
    /// a oneway call whose arguments are raw parcel data (after the interface's header, which
    /// libgbinder writes): 0 when sent
    pub fn oneway(&self, code: u32, data: &[u8]) -> i32 {
        unsafe {
            let req = gbinder_client_new_request(self.0);
            let mut w = GBinderWriter { d: [ptr::null(); 4] };
            gbinder_local_request_init_writer(req, &mut w);
            gbinder_writer_append_bytes(&mut w, data.as_ptr() as *const c_void, data.len());
            let r = gbinder_client_transact_sync_oneway(self.0, code, req);
            gbinder_local_request_unref(req);
            r
        }
    }

    /// a call; the reply's exception code (0: none) and, when `want_string`, its first String16
    pub fn call(&self, code: u32, args: &[Arg], want_string: bool) -> Result<Option<String>, String> {
        unsafe {
            let req = gbinder_client_new_request(self.0);
            for a in args {
                match a {
                    Arg::Str(s) => {
                        gbinder_local_request_append_string16(req, cs(s).as_ptr());
                    }
                    Arg::Int(i) => {
                        gbinder_local_request_append_int32(req, *i as u32);
                    }
                }
            }
            let mut status = 0;
            let reply = gbinder_client_transact_sync_reply(self.0, code, req, &mut status);
            gbinder_local_request_unref(req);
            if reply.is_null() || status != 0 {
                return Err(format!("transaction {code}: status {status}"));
            }
            let mut r = Reader(GBinderReader { d: [ptr::null(); 6] });
            gbinder_remote_reply_init_reader(reply, &mut r.0);
            let exception = r.i32().unwrap_or(-1);
            let s = if exception == 0 && want_string { r.string16() } else { None };
            gbinder_remote_reply_unref(reply);
            if exception != 0 {
                return Err(format!("transaction {code}: exception {exception}"));
            }
            Ok(s)
        }
    }
}
