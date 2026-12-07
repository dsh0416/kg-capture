use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(feature = "embed-runtime")]
const EMBEDDED_INJECTOR: &[u8] = include_bytes!(env!("KG_CAPTURE_EMBED_INJECTOR_PATH"));
#[cfg(feature = "embed-runtime")]
const EMBEDDED_HOOK: &[u8] = include_bytes!(env!("KG_CAPTURE_EMBED_HOOK_PATH"));

#[derive(Clone, Debug)]
pub struct ExtractedRuntime {
    pub injector: PathBuf,
    pub hook: PathBuf,
}

#[cfg(feature = "embed-runtime")]
pub fn extract() -> Result<Option<ExtractedRuntime>, String> {
    let root = runtime_root_dir();
    extract_bundle(&root, EMBEDDED_INJECTOR, EMBEDDED_HOOK).map(Some)
}

#[cfg(not(feature = "embed-runtime"))]
pub fn extract() -> Result<Option<ExtractedRuntime>, String> {
    Ok(None)
}

#[allow(dead_code)]
fn runtime_root_dir() -> PathBuf {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir)
        .join("kg-capture")
        .join("runtime")
}

#[allow(dead_code)]
fn extract_bundle(
    root: &Path,
    injector_bytes: &[u8],
    hook_bytes: &[u8],
) -> Result<ExtractedRuntime, String> {
    let digest = bundle_fingerprint(injector_bytes, hook_bytes);
    let directory = root.join(digest);
    fs::create_dir_all(&directory).map_err(|error| {
        format!(
            "create runtime extraction directory {}: {error}",
            directory.display()
        )
    })?;

    let injector = directory.join("kg-capture-injector.exe");
    let hook = directory.join("kg_capture_hook.dll");
    ensure_extracted_file(&injector, injector_bytes)?;
    ensure_extracted_file(&hook, hook_bytes)?;

    Ok(ExtractedRuntime { injector, hook })
}

#[allow(dead_code)]
fn ensure_extracted_file(destination: &Path, expected: &[u8]) -> Result<(), String> {
    if file_matches(destination, expected) {
        return Ok(());
    }

    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let file_name = destination
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("runtime");
    let temp_path = parent.join(format!(
        ".{file_name}-{}-{}.tmp",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));

    let write_result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        file.write_all(expected)?;
        file.sync_all()?;
        drop(file);
        replace_file(&temp_path, destination)
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        // Another instance may have extracted the exact same file concurrently,
        // or a running process may already have the identical DLL mapped.
        if file_matches(destination, expected) {
            return Ok(());
        }
        return Err(format!(
            "extract embedded runtime file {}: {error}",
            destination.display()
        ));
    }

    Ok(())
}

#[allow(dead_code)]
fn file_matches(path: &Path, expected: &[u8]) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if metadata.len() != expected.len() as u64 {
        return false;
    }
    fs::read(path).is_ok_and(|actual| actual == expected)
}

#[allow(dead_code)]
fn bundle_fingerprint(injector_bytes: &[u8], hook_bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(&(injector_bytes.len() as u64).to_le_bytes());
    hasher.update(injector_bytes);
    hasher.update(&(hook_bytes.len() as u64).to_le_bytes());
    hasher.update(hook_bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[cfg(windows)]
#[allow(dead_code)]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::core::PCWSTR;

    let source: Vec<u16> = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(destination.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|_| io::Error::last_os_error())
}

#[cfg(not(windows))]
#[allow(dead_code)]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(source, destination)
}

/// Minimal FIPS 180-4 SHA-256 implementation for content-addressed extraction directories.
#[allow(dead_code)]
struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bytes: u64,
}

#[allow(dead_code)]
impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: [0; 64],
            buffer_len: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().expect("64-byte chunk");
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_bytes.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;
        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..64].fill(0);
            let block = self.buffer;
            self.compress(&block);
            self.buffer_len = 0;
        }
        self.buffer[self.buffer_len..56].fill(0);
        self.buffer[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut output = [0u8; 32];
        for (index, word) in self.state.iter().enumerate() {
            output[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        output
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (index, chunk) in block.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes(chunk.try_into().expect("4-byte word"));
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&k, &word) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_vector() {
        let mut hasher = Sha256::new();
        hasher.update(b"abc");
        let digest = hasher.finalize();
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn extract_bundle_writes_and_reuses_content_addressed_files() {
        let root = env::temp_dir().join(format!("kg-capture-embed-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);

        let first = extract_bundle(&root, b"injector-v1", b"hook-v1").unwrap();
        assert_eq!(fs::read(&first.injector).unwrap(), b"injector-v1");
        assert_eq!(fs::read(&first.hook).unwrap(), b"hook-v1");

        // Second extraction reuses exact same paths idempotently.
        let second = extract_bundle(&root, b"injector-v1", b"hook-v1").unwrap();
        assert_eq!(first.injector, second.injector);
        assert_eq!(first.hook, second.hook);

        // Updated payload extracts into a distinct content-addressed folder.
        let third = extract_bundle(&root, b"injector-v2", b"hook-v2").unwrap();
        assert_ne!(first.injector, third.injector);
        assert_eq!(fs::read(&third.injector).unwrap(), b"injector-v2");
        assert_eq!(fs::read(&third.hook).unwrap(), b"hook-v2");

        let _ = fs::remove_dir_all(&root);
    }
}
