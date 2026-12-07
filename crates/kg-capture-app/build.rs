use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const X86_MACHINE: u16 = 0x014c;

fn main() {
    println!("cargo:rerun-if-env-changed=KG_CAPTURE_EMBED_INJECTOR");
    println!("cargo:rerun-if-env-changed=KG_CAPTURE_EMBED_HOOK");

    if env::var_os("CARGO_FEATURE_EMBED_RUNTIME").is_none() {
        return;
    }

    let injector = resolve_artifact("KG_CAPTURE_EMBED_INJECTOR", "kg-capture-injector.exe");
    let hook = resolve_artifact("KG_CAPTURE_EMBED_HOOK", "kg_capture_hook.dll");

    verify_x86_pe(&injector);
    verify_x86_pe(&hook);

    println!("cargo:rerun-if-changed={}", injector.display());
    println!("cargo:rerun-if-changed={}", hook.display());
    println!(
        "cargo:rustc-env=KG_CAPTURE_EMBED_INJECTOR_PATH={}",
        injector.display()
    );
    println!(
        "cargo:rustc-env=KG_CAPTURE_EMBED_HOOK_PATH={}",
        hook.display()
    );
}

fn resolve_artifact(env_var: &str, file_name: &str) -> PathBuf {
    let candidate = if let Some(path) = env::var_os(env_var) {
        PathBuf::from(path)
    } else {
        let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
        let workspace_root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .expect("workspace root");
        let profile = env::var("PROFILE").unwrap_or_else(|_| "release".into());
        workspace_root
            .join("target")
            .join("i686-pc-windows-msvc")
            .join(profile)
            .join(file_name)
    };

    if !candidate.is_file() {
        panic!(
            "embed-runtime requires x86 artifact {file_name} at {}; build i686-pc-windows-msvc targets first or set {env_var}",
            candidate.display()
        );
    }

    fs::canonicalize(&candidate).unwrap_or(candidate)
}

fn verify_x86_pe(path: &Path) {
    let bytes = fs::read(path).unwrap_or_else(|error| {
        panic!("read embedded x86 artifact {}: {error}", path.display());
    });
    if bytes.get(..2) != Some(b"MZ") {
        panic!("{} is not a valid PE binary (missing MZ)", path.display());
    }
    let pe_offset_bytes: [u8; 4] = bytes
        .get(0x3c..0x40)
        .unwrap_or_else(|| panic!("{} is truncated before PE offset", path.display()))
        .try_into()
        .expect("4-byte PE offset");
    let pe_offset = u32::from_le_bytes(pe_offset_bytes) as usize;
    if bytes.get(pe_offset..pe_offset + 4) != Some(b"PE\0\0") {
        panic!("{} is missing PE signature", path.display());
    }
    let machine_bytes: [u8; 2] = bytes
        .get(pe_offset + 4..pe_offset + 6)
        .unwrap_or_else(|| panic!("{} is truncated before COFF machine", path.display()))
        .try_into()
        .expect("2-byte COFF machine");
    let machine = u16::from_le_bytes(machine_bytes);
    if machine != X86_MACHINE {
        panic!(
            "{} has PE machine 0x{machine:04x}, expected x86 (0x{X86_MACHINE:04x})",
            path.display()
        );
    }
}
