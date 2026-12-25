//! Minimal `fxc.exe` replacement for the Windows build.
//!
//! GPUI's build script shells out to the Windows SDK's `fxc.exe` when it
//! compiles HLSL shaders (debug builds compile too; release embeds the
//! bytecode). Requiring a full Windows SDK is unnecessary because the shader
//! compiler ships with Windows as `d3dcompiler_47.dll`; this tool implements
//! the small `fxc` command line GPUI uses (`/T`, `/E`, `/Fo`, `/Fh`, `/Vn`,
//! `/O3`, `/Od`, `/Zi`) directly on top of `D3DCompileFromFile`.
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

const D3DCOMPILE_DEBUG: u32 = 0x0000_0001;
const D3DCOMPILE_SKIP_OPTIMIZATION: u32 = 0x0000_0002;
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
    let mut object: Option<OsString> = None;
    let mut variable: Option<String> = None;
    let mut shader: Option<OsString> = None;
    let mut debug = false;
    let mut skip_optimization = false;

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
            "/Fo" | "-Fo" => {
                object = Some(
                    args.next()
                        .unwrap_or_else(|| fail("/Fo needs an output path")),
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
            "/Od" | "-Od" => skip_optimization = true,
            "/Zi" | "-Zi" => debug = true,
            "/O3" | "-O3" | "/O1" | "-O1" | "/O2" | "-O2" => {
                // Explicit optimization flags select the default /O3 path.
            }
            _ if flag.starts_with('/') || flag.starts_with('-') => {
                // Ignore flags a later GPUI version may add.
            }
            _ => shader = Some(arg),
        }
    }

    let (Some(target), Some(entry), Some(shader)) = (target, entry, shader) else {
        fail("usage: fxc /T <profile> /E <entry> /Fo <object> [/Fh <header> /Vn <name>] <shader>");
    };
    if header.is_none() && object.is_none() {
        fail("either /Fo or /Fh is required");
    }
    if header.is_some() && variable.is_none() {
        fail("/Fh needs /Vn");
    }

    let shader = Path::new(&shader);
    let shader_wide = wide(shader);
    let entry = ascii_nul(&entry);
    let target = ascii_nul(&target);
    let mut flags = if skip_optimization {
        D3DCOMPILE_SKIP_OPTIMIZATION
    } else {
        D3DCOMPILE_OPTIMIZATION_LEVEL3
    };
    if debug {
        flags |= D3DCOMPILE_DEBUG;
    }

    let mut code: *mut std::ffi::c_void = ptr::null_mut();
    let mut errors: *mut std::ffi::c_void = ptr::null_mut();
    let hr = unsafe {
        D3DCompileFromFile(
            shader_wide.as_ptr(),
            ptr::null(),
            D3D_COMPILE_STANDARD_FILE_INCLUDE,
            entry.as_ptr(),
            target.as_ptr(),
            flags,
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
    let mut result = Ok(());
    if let Some(object) = object {
        result = write_object(Path::new(&object), bytes);
    }
    if result.is_ok()
        && let (Some(header), Some(variable)) = (header, variable)
    {
        result = write_header(Path::new(&header), &variable, bytes);
    }
    unsafe { release_blob(code) };
    if let Err(error) = result {
        fail(error);
    }
}

fn write_object(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn write_header(path: &Path, variable: &str, bytes: &[u8]) -> Result<(), String> {
    let output = File::create(path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    let mut output = BufWriter::new(output);
    let write = |output: &mut BufWriter<File>| -> std::io::Result<()> {
        writeln!(output, "const BYTE {variable}[] =")?;
        writeln!(output, "{{")?;
        for (index, byte) in bytes.iter().enumerate() {
            if index % 16 == 0 {
                write!(output, "    ")?;
            }
            write!(output, "0x{byte:02x},")?;
            if index % 16 == 15 || index + 1 == bytes.len() {
                writeln!(output)?;
            } else {
                write!(output, " ")?;
            }
        }
        writeln!(output, "}};")?;
        output.flush()
    };
    write(&mut output).map_err(|error| format!("cannot write {}: {error}", path.display()))
}
