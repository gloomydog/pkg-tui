//! Minimal libarchive binding: iterate over the files of a tarball.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[repr(C)]
struct Archive {
    _p: [u8; 0],
}
#[repr(C)]
struct ArchiveEntry {
    _p: [u8; 0],
}

// libarchive is what pacman itself reads databases and packages with.
#[link(name = "archive")]
unsafe extern "C" {
    fn archive_read_new() -> *mut Archive;
    fn archive_read_support_filter_all(a: *mut Archive) -> c_int;
    fn archive_read_support_format_tar(a: *mut Archive) -> c_int;
    fn archive_read_open_filename(a: *mut Archive, f: *const c_char, block: usize) -> c_int;
    fn archive_read_open_memory(a: *mut Archive, buf: *const c_void, len: usize) -> c_int;
    fn archive_read_next_header(a: *mut Archive, e: *mut *mut ArchiveEntry) -> c_int;
    fn archive_entry_pathname(e: *mut ArchiveEntry) -> *const c_char;
    fn archive_entry_symlink(e: *mut ArchiveEntry) -> *const c_char;
    fn archive_read_data(a: *mut Archive, buf: *mut c_void, len: usize) -> isize;
    fn archive_error_string(a: *mut Archive) -> *const c_char;
    fn archive_read_free(a: *mut Archive) -> c_int;
}
const EOF: c_int = 1;
const WARN: c_int = -20;

pub enum Source<'a> {
    File(&'a Path),
    Memory(&'a [u8]),
}

pub struct Item<'a> {
    pub path: &'a str,
    pub symlink: Option<&'a str>,
    pub data: &'a [u8],
    /// The file was longer than the limit.
    pub truncated: bool,
}

/// Call `f` for every entry, with at most `limit` bytes of its contents, until
/// it returns false.
pub fn each(src: Source, limit: usize, mut f: impl FnMut(Item) -> bool) -> Result<(), String> {
    let path = match src {
        Source::File(p) => CString::new(p.as_os_str().as_bytes()).map_err(|e| e.to_string())?,
        Source::Memory(_) => CString::default(),
    };
    let mut data = Vec::new();
    let mut buf = vec![0u8; 64 << 10];
    // SAFETY: `a` is valid from archive_read_new until archive_read_free, and
    // `path` and `src` outlive it. Entry strings are copied before the next
    // libarchive call, and reads are bounded by the buffer length.
    unsafe {
        let string = |p: *const c_char| {
            (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
        };
        let a = archive_read_new();
        if a.is_null() {
            return Err("libarchive: out of memory".into());
        }
        archive_read_support_filter_all(a);
        archive_read_support_format_tar(a);
        let mut status = match src {
            Source::File(_) => archive_read_open_filename(a, path.as_ptr(), 128 << 10),
            Source::Memory(m) => archive_read_open_memory(a, m.as_ptr().cast(), m.len()),
        };
        while status >= WARN {
            let mut entry = std::ptr::null_mut();
            status = archive_read_next_header(a, &mut entry);
            if status == EOF || status < WARN {
                break;
            }
            // Never skip an entry: a name we cannot read is worth seeing.
            let path = string(archive_entry_pathname(entry)).unwrap_or_else(|| "?".into());
            let symlink = string(archive_entry_symlink(entry));
            data.clear();
            while data.len() <= limit {
                let n = archive_read_data(a, buf.as_mut_ptr().cast(), buf.len());
                if n <= 0 {
                    status = n as c_int;
                    break;
                }
                data.extend_from_slice(&buf[..n as usize]);
            }
            if status < WARN {
                break;
            }
            // A negative status is a warning: the contents may be incomplete.
            let truncated = data.len() > limit || status < 0;
            data.truncate(limit);
            if !f(Item { path: &path, symlink: symlink.as_deref(), data: &data, truncated }) {
                status = EOF;
                break;
            }
        }
        let res = if status == EOF {
            Ok(())
        } else {
            Err(string(archive_error_string(a)).unwrap_or_else(|| "libarchive".into()))
        };
        archive_read_free(a);
        res
    }
}
