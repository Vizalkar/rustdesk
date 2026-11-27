use super::ffi::{
    xcb_connect, xcb_connection_t, xcb_disconnect, xcb_generate_id, xcb_get_setup,
    xcb_setup_roots_iterator,
};
use hbb_common::libc;
use std::{ptr, time::Duration};

#[repr(C)]
struct XcbQueryExtensionReply {
    response_type: u8,
    pad0: u8,
    sequence: u16,
    length: u32,
    present: u8,
    major_opcode: u8,
    first_event: u8,
    first_error: u8,
}

#[repr(C)]
struct XcbGenericEvent {
    response_type: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XcbCookie {
    sequence: u32,
}

#[link(name = "xcb")]
extern "C" {
    fn xcb_get_extension_data(
        c: *mut xcb_connection_t,
        ext: *mut libc::c_void,
    ) -> *const XcbQueryExtensionReply;
    fn xcb_flush(c: *mut xcb_connection_t) -> i32;
    fn xcb_get_file_descriptor(c: *mut xcb_connection_t) -> i32;
    fn xcb_poll_for_event(c: *mut xcb_connection_t) -> *mut XcbGenericEvent;
}

type QueryVersionFn = unsafe extern "C" fn(*mut xcb_connection_t, u32, u32) -> XcbCookie;
type QueryVersionReplyFn = unsafe extern "C" fn(
    *mut xcb_connection_t,
    XcbCookie,
    *mut *mut libc::c_void,
) -> *mut libc::c_void;
type CreateFn = unsafe extern "C" fn(*mut xcb_connection_t, u32, u32, u8) -> XcbCookie;
type SubtractFn = unsafe extern "C" fn(*mut xcb_connection_t, u32, u32, u32) -> XcbCookie;

const XCB_DAMAGE_REPORT_LEVEL_NON_EMPTY: u8 = 3;

/// Reports when anything on the X screen was redrawn, so capture can start right after a change
/// instead of at the next fixed tick. libxcb-damage is loaded at runtime; without it, `new`
/// returns None and capture keeps its fixed tick.
pub struct DamageWatcher {
    conn: *mut xcb_connection_t,
    damage: u32,
    notify_event: u8,
    subtract: SubtractFn,
    lib: *mut libc::c_void,
}

unsafe impl Send for DamageWatcher {}

unsafe fn sym<T>(lib: *mut libc::c_void, name: &[u8]) -> Option<T> {
    let p = libc::dlsym(lib, name.as_ptr() as *const libc::c_char);
    if p.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy(&p))
    }
}

impl DamageWatcher {
    pub fn new() -> Option<Self> {
        unsafe {
            let lib = libc::dlopen(
                b"libxcb-damage.so.0\0".as_ptr() as *const libc::c_char,
                libc::RTLD_NOW,
            );
            if lib.is_null() {
                return None;
            }
            let watcher = Self::init(lib);
            if watcher.is_none() {
                libc::dlclose(lib);
            }
            watcher
        }
    }

    unsafe fn init(lib: *mut libc::c_void) -> Option<Self> {
        let ext_id = libc::dlsym(lib, b"xcb_damage_id\0".as_ptr() as *const libc::c_char);
        let query_version: QueryVersionFn = sym(lib, b"xcb_damage_query_version\0")?;
        let query_version_reply: QueryVersionReplyFn =
            sym(lib, b"xcb_damage_query_version_reply\0")?;
        let create: CreateFn = sym(lib, b"xcb_damage_create\0")?;
        let subtract: SubtractFn = sym(lib, b"xcb_damage_subtract\0")?;
        if ext_id.is_null() {
            return None;
        }
        let conn = xcb_connect(ptr::null(), ptr::null_mut());
        if conn.is_null() {
            return None;
        }
        let ext = xcb_get_extension_data(conn, ext_id);
        let reply = if ext.is_null() || (*ext).present == 0 {
            ptr::null_mut()
        } else {
            query_version_reply(conn, query_version(conn, 1, 1), ptr::null_mut())
        };
        let it = xcb_setup_roots_iterator(xcb_get_setup(conn));
        if reply.is_null() || it.data.is_null() {
            libc::free(reply);
            xcb_disconnect(conn);
            return None;
        }
        libc::free(reply);
        let damage = xcb_generate_id(conn);
        create(
            conn,
            damage,
            (*it.data).root,
            XCB_DAMAGE_REPORT_LEVEL_NON_EMPTY,
        );
        xcb_flush(conn);
        Some(Self {
            conn,
            damage,
            notify_event: (*ext).first_event,
            subtract,
            lib,
        })
    }

    fn drain(&mut self) -> bool {
        let mut damaged = false;
        unsafe {
            loop {
                let e = xcb_poll_for_event(self.conn);
                if e.is_null() {
                    break;
                }
                if (*e).response_type & 0x7f == self.notify_event {
                    damaged = true;
                }
                libc::free(e as *mut _);
            }
            if damaged {
                (self.subtract)(self.conn, self.damage, 0, 0);
                xcb_flush(self.conn);
            }
        }
        damaged
    }

    /// Forget damage reported so far; call right before capturing.
    pub fn clear(&mut self) {
        self.drain();
    }

    /// Wait until the screen is redrawn or `timeout` passes.
    pub fn wait(&mut self, timeout: Duration) {
        if self.drain() {
            return;
        }
        let mut pfd = libc::pollfd {
            fd: unsafe { xcb_get_file_descriptor(self.conn) },
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        unsafe { libc::poll(&mut pfd, 1, ms) };
        self.drain();
    }
}

impl Drop for DamageWatcher {
    fn drop(&mut self) {
        unsafe {
            xcb_disconnect(self.conn);
            libc::dlclose(self.lib);
        }
    }
}
