//! Minimal `fxc.exe` replacement for the Windows build.
//!
//! GPUI's build script shells out to the Windows SDK's `fxc.exe` when release
//! shaders are embedded (`debug-assertions = false`). Requiring a full Windows
//! SDK is unnecessary because the shader compiler ships with Windows as
//! `d3dcompiler_47.dll`; this tool implements the small `fxc` command line GPUI
//! uses (`/T`, `/E`, `/Fh`, `/Vn`, `/O3`) directly on top of `D3DCompileFromFile`.
//!
//! `scripts/env.ps1` builds this file with `rustc` into `target/tools/fxc.exe`
//! and points `GPUI_FXC_PATH` at it. It is intentionally dependency-free so it
//! can be built before Cargo starts (and before the GPUI crate is configured).

use std::ffi::OsString;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

const D3DCOMPILE_OPTIMIZATION_LEVEL3: u32 = 0x0000_8000;
/// `D3D_COMPILE_STANDARD_FILE_INCLUDE` from d3dcompiler.h.
const D3D_COMPILE_STANDARD_FILE_INCLUDE: *const std::ffi::c_void = 1usize as *const _;

#[repr(C)]
struct ID3DBlobVtbl {
    query_interface: unsafe extern "system" fn(
        *mut std::ffi::c_void,
        *const u8,
        *mut *mut std::ffi::c_void,
    ) -> i32,
    add_ref: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    get_buffer_pointer: unsafe extern "system" fn(*mut std::ffi::c_void) -> *mut std::ffi::c_void,
    get_buffer_size: unsafe extern "system" fn(*mut std::ffi::c_void) -> usize,
}

#[link(name = "d3dcompiler_47", kind = "raw-dylib")]
unsafe extern "system" {
    fn D3DCompileFromFile(
        file_name: *const u16,
        defines: *const std::ffi::c_void,
        include: *const std::ffi::c_void,
        entry_point: *const u8,
        target: *const u8,
        flags1: u32,
        flags2: u32,
        code: *mut *mut std::ffi::c_void,
        error_messages: *mut *mut std::ffi::c_void,
    ) -> i32;
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn ascii_nul(value: &str) -> Vec<u8> {
    value.bytes().chain(Some(0)).collect()
}

unsafe fn blob_vtbl(blob: *mut std::ffi::c_void) -> *const ID3DBlobVtbl {
    unsafe { *(blob as *const *const ID3DBlobVtbl) }
}

unsafe fn blob_bytes(blob: *mut std::ffi::c_void) -> &'static [u8] {
    unsafe {
        let vtbl = blob_vtbl(blob);
        let pointer = ((*vtbl).get_buffer_pointer)(blob) as *const u8;
        let size = ((*vtbl).get_buffer_size)(blob);
        std::slice::from_raw_parts(pointer, size)
    }
}

unsafe fn release_blob(blob: *mut std::ffi::c_void) {
    if !blob.is_null() {
        unsafe {
            let vtbl = blob_vtbl(blob);
            ((*vtbl).release)(blob);
        }
    }
}

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("fxc-shim: {message}");
    std::process::exit(1);
}

fn main() {
    let mut target: Option<String> = None;
    let mut entry: Option<String> = None;
    let mut header: Option<OsString> = None;
    let mut variable: Option<String> = None;
    let mut shader: Option<OsString> = None;

    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let flag = arg.to_string_lossy();
        match flag.as_ref() {
            "/T" | "-T" => {
                target = Some(
                    args.next()
                        .unwrap_or_else(|| fail("/T needs a shader profile"))
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "/E" | "-E" => {
                entry = Some(
                    args.next()
                        .unwrap_or_else(|| fail("/E needs an entry point"))
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "/Fh" | "-Fh" => {
                header = Some(
                    args.next()
                        .unwrap_or_else(|| fail("/Fh needs an output path")),
                );
            }
            "/Vn" | "-Vn" => {
                variable = Some(
                    args.next()
                        .unwrap_or_else(|| fail("/Vn needs a variable name"))
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "/O3" | "-O3" => {
                // The shim always compiles with optimization level 3.
            }
            _ if flag.starts_with('/') || flag.starts_with('-') => {
                // Ignore flags a later GPUI version may add.
            }
            _ => shader = Some(arg),
        }
    }

    let (Some(target), Some(entry), Some(header), Some(variable), Some(shader)) =
        (target, entry, header, variable, shader)
    else {
        fail("usage: fxc /T <profile> /E <entry> /Fh <header> /Vn <name> /O3 <shader>");
    };

    let shader = Path::new(&shader);
    let shader_wide = wide(shader);
    let entry = ascii_nul(&entry);
    let target = ascii_nul(&target);

    let mut code: *mut std::ffi::c_void = ptr::null_mut();
    let mut errors: *mut std::ffi::c_void = ptr::null_mut();
    let hr = unsafe {
        D3DCompileFromFile(
            shader_wide.as_ptr(),
            ptr::null(),
            D3D_COMPILE_STANDARD_FILE_INCLUDE,
            entry.as_ptr(),
            target.as_ptr(),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            &mut errors,
        )
    };

    if hr < 0 {
        if !errors.is_null() {
            let message = unsafe { blob_bytes(errors) };
            eprintln!("{}", String::from_utf8_lossy(message));
        }
        unsafe {
            release_blob(errors);
            release_blob(code);
        }
        fail(format!("D3DCompileFromFile failed (0x{hr:08x})"));
    }
    if code.is_null() {
        fail("D3DCompileFromFile returned no shader bytes");
    }

    let bytes = unsafe { blob_bytes(code) };
    let output = File::create(Path::new(&header)).unwrap_or_else(|error| {
        fail(format!(
            "cannot create {}: {error}",
            Path::new(&header).display()
        ))
    });
    let mut output = BufWriter::new(output);

    writeln!(output, "const BYTE {variable}[] =").unwrap();
    writeln!(output, "{{").unwrap();
    for (index, byte) in bytes.iter().enumerate() {
        if index % 16 == 0 {
            write!(output, "    ").unwrap();
        }
        write!(output, "0x{byte:02x},").unwrap();
        if index % 16 == 15 || index + 1 == bytes.len() {
            writeln!(output).unwrap();
        } else {
            write!(output, " ").unwrap();
        }
    }
    writeln!(output, "}};").unwrap();

    let flush = output.flush();
    unsafe { release_blob(code) };
    if let Err(error) = flush {
        fail(format!(
            "cannot write {}: {error}",
            Path::new(&header).display()
        ));
    }
}
