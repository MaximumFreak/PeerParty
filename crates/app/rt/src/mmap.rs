//! The overlay's frame block in a file both sides map (`ShmBacking::FileMmap`): this
//! process `mmap`s it shared and writes frames into it (host/frame.rs), and the hook in
//! the game maps the same file through Wine (`CreateFileMappingW` on its `Z:\...` name)
//! and draws it inside the game's own frames, which is what shows inside Gamescope.

use std::os::fd::AsRawFd;

/// A shared, read-write mapping of a whole file, unmapped on drop.
pub struct Mmap {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: the mapping is plain shared memory owned by this value; who writes when is the
// frame block's own sequence lock (`peerparty_protocol::shm`).
unsafe impl Send for Mmap {}

impl Mmap {
    /// Maps the first `len` bytes of `file` (opened for reading and writing), shared, so
    /// what is written reaches every other mapping of it.
    pub fn shared(file: &std::fs::File, len: usize) -> std::io::Result<Mmap> {
        if len == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "an empty mapping",
            ));
        }
        // SAFETY: `file` is a valid open read-write file descriptor and `len > 0` (checked
        // above); the returned pointer is validated against `libc::MAP_FAILED` below.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Mmap {
            ptr: ptr.cast(),
            len,
        })
    }

    /// The mapping's first byte (page aligned).
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }

    /// Length of the mapped region in bytes.
    #[cfg(test)]
    #[expect(
        clippy::len_without_is_empty,
        reason = "non-empty memory mapping helper used in tests"
    )]
    pub fn len(&self) -> usize {
        self.len
    }
}

impl Drop for Mmap {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` come from a successful `libc::mmap` in `shared`
        // and `Drop` unmaps the region exactly once.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::transport::FileShm;

    /// Bytes written through the mapping are the file's, as another reader sees them.
    #[test]
    fn a_shared_mapping_writes_the_file() {
        let dir = std::env::temp_dir();
        let path = FileShm::path_in(&dir, std::process::id(), &[0x5a, 0xa5]);
        let shm = FileShm::create(&path, 8192).unwrap();
        let map = Mmap::shared(&shm.file, 8192).unwrap();
        assert_eq!(map.len(), 8192);
        assert_eq!(map.as_ptr() as usize % 4096, 0, "page aligned");
        // SAFETY: `map` is a valid writable 8192-byte mapping, so offset 4100 is in bounds.
        unsafe { map.as_ptr().add(4100).write(0x42) };
        drop(map);
        assert_eq!(std::fs::read(&path).unwrap()[4100], 0x42);
        shm.remove().unwrap();
        assert!(Mmap::shared(&std::fs::File::open("/dev/null").unwrap(), 0).is_err());
    }

    #[test]
    fn shared_rejects_zero_length_with_invalid_input() -> std::io::Result<()> {
        let dev_null = std::fs::File::open("/dev/null")?;
        let err = match Mmap::shared(&dev_null, 0) {
            Ok(_) => panic!("zero-length mapping must fail"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        Ok(())
    }

    #[test]
    fn two_shared_mappings_observe_each_other_writes() -> std::io::Result<()> {
        let dir = std::env::temp_dir();
        let path = FileShm::path_in(&dir, std::process::id(), &[0x11, 0x22]);
        let len: usize = 8192;
        let shm = FileShm::create(&path, len as u64)?;
        let writer = Mmap::shared(&shm.file, len)?;
        let reader = Mmap::shared(&shm.file, len)?;
        assert_eq!(writer.len(), len);
        assert_eq!(reader.len(), len);

        for (offset, byte) in [
            (0usize, 0x1au8),
            (4095, 0x2b),
            (4096, 0x3c),
            (len - 1, 0x4d),
        ] {
            // SAFETY: both mappings are valid and `len` bytes long; every offset is `< len`.
            unsafe {
                writer.as_ptr().add(offset).write(byte);
                assert_eq!(reader.as_ptr().add(offset).read(), byte);
            }
        }

        drop(writer);
        // SAFETY: `reader` holds an independent mapping of the same file of length `len`.
        unsafe {
            reader.as_ptr().add(128).write(0x99);
            assert_eq!(reader.as_ptr().add(128).read(), 0x99);
        }
        drop(reader);
        shm.remove()?;
        Ok(())
    }

    #[test]
    fn shared_mapping_persists_across_remap() -> std::io::Result<()> {
        let dir = std::env::temp_dir();
        let path = FileShm::path_in(&dir, std::process::id(), &[0x33, 0x44]);
        let len: usize = 8192;
        let shm = FileShm::create(&path, len as u64)?;
        {
            let map = Mmap::shared(&shm.file, len)?;
            // SAFETY: `map` is valid for `len` bytes; slice spans the 4096-byte page boundary.
            unsafe {
                let dst = std::slice::from_raw_parts_mut(map.as_ptr().add(4092), 8);
                dst.copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
            }
        }
        {
            let remapped = Mmap::shared(&shm.file, len)?;
            // SAFETY: `remapped` is valid for `len` bytes; slice spans the same 8 bytes.
            let got = unsafe { std::slice::from_raw_parts(remapped.as_ptr().add(4092), 8) };
            assert_eq!(got, &[1, 2, 3, 4, 5, 6, 7, 8]);
        }
        shm.remove()?;
        Ok(())
    }
}
