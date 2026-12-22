//! Image and snapshot files: positional I/O and sparseness.
//!
//! Positional I/O is [`PositionalIo`]. On Windows, unlike Unix, it moves
//! the file's cursor, which a handle and its `try_clone`s share: whatever
//! reads one of those sequentially must keep its own position instead
//! ([`PositionalReader`]).
//!
//! The images are mostly holes. Unix file systems make them on their own;
//! NTFS only in a file marked sparse, so lengthen images with
//! [`set_len_sparse`] and copy them with [`copy_sparse`].

use std::{
    fs::File,
    io::{self, Read},
    ops::Range,
    path::Path,
};

/// Reads and writes at an offset, safe to use from several threads.
pub trait PositionalIo {
    /// One read at `offset`: it may be short, and is 0 bytes at or past
    /// the end.
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize>;

    /// One write at `offset`: it may be short. Writing past the end
    /// lengthens the file, the gap reading as zeros.
    fn write_at(&self, data: &[u8], offset: u64) -> io::Result<usize>;

    /// Fills `buffer` from `offset`, or fails with
    /// [`io::ErrorKind::UnexpectedEof`].
    fn read_exact_at(&self, mut buffer: &mut [u8], mut offset: u64) -> io::Result<()> {
        while !buffer.is_empty() {
            match self.read_at(buffer, offset) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "failed to fill whole buffer",
                    ));
                }
                Ok(count) => {
                    buffer = &mut buffer[count..];
                    offset += count as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Writes all of `data` at `offset`.
    fn write_all_at(&self, mut data: &[u8], mut offset: u64) -> io::Result<()> {
        while !data.is_empty() {
            match self.write_at(data, offset) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write whole buffer",
                    ));
                }
                Ok(count) => {
                    data = &data[count..];
                    offset += count as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

impl PositionalIo for File {
    #[cfg(unix)]
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        std::os::unix::fs::FileExt::read_at(self, buffer, offset)
    }

    #[cfg(unix)]
    fn write_at(&self, data: &[u8], offset: u64) -> io::Result<usize> {
        std::os::unix::fs::FileExt::write_at(self, data, offset)
    }

    #[cfg(windows)]
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        std::os::windows::fs::FileExt::seek_read(self, buffer, offset)
    }

    #[cfg(windows)]
    fn write_at(&self, data: &[u8], offset: u64) -> io::Result<usize> {
        std::os::windows::fs::FileExt::seek_write(self, data, offset)
    }
}

/// Reads a file on from an offset of its own, leaving the handle's cursor
/// out of it.
pub struct PositionalReader {
    file: File,
    offset: u64,
}

impl PositionalReader {
    pub fn new(file: File, offset: u64) -> Self {
        Self { file, offset }
    }
}

impl Read for PositionalReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = PositionalIo::read_at(&self.file, buffer, self.offset)?;
        self.offset += count as u64;
        Ok(count)
    }
}

/// [`File::set_len`] for a file that is to stay mostly holes. A file system
/// without sparse files (FAT, exFAT) allocates the whole length.
pub fn set_len_sparse(file: &File, len: u64) -> io::Result<()> {
    #[cfg(windows)]
    windows::mark_sparse(file);
    file.set_len(len)
}

/// The parts of the first `len` bytes of `file` that hold data, ascending
/// and apart; what lies between them reads as zeros. A range may hold
/// zeros too (file systems allocate in blocks, and one that cannot tell
/// reports everything).
pub fn data_ranges(file: &File, len: u64) -> io::Result<Vec<Range<u64>>> {
    #[cfg(unix)]
    return unix::data_ranges(file, len);
    #[cfg(windows)]
    return windows::data_ranges(file, len);
}

/// The bytes of the host's storage `file` takes.
pub fn allocated_bytes(file: &File) -> io::Result<u64> {
    #[cfg(unix)]
    return Ok(std::os::unix::fs::MetadataExt::blocks(&file.metadata()?) * 512);
    #[cfg(windows)]
    return windows::allocated_bytes(file);
}

/// [`std::fs::copy`] that keeps the holes of `source`.
pub fn copy_sparse(source: &Path, target: &Path) -> io::Result<()> {
    // The Unix copies do (a clone on APFS, `copy_file_range` on Linux).
    #[cfg(unix)]
    return std::fs::copy(source, target).map(drop);
    // `CopyFile` writes the holes out.
    #[cfg(windows)]
    return copy_data(source, target);
}

/// Copies the data of `source` into a new sparse file at `target`.
#[cfg(any(windows, test))]
fn copy_data(source: &Path, target: &Path) -> io::Result<()> {
    /// Bytes copied at a time, and the unit NTFS allocates sparse files in.
    const CHUNK: usize = 64 * 1024;
    let input = File::open(source)?;
    let metadata = input.metadata()?;
    let output = File::create(target)?;
    set_len_sparse(&output, metadata.len())?;
    let mut buffer = vec![0; CHUNK];
    for range in data_ranges(&input, metadata.len())? {
        let mut offset = range.start;
        while offset < range.end {
            let chunk = &mut buffer[..(range.end - offset).min(CHUNK as u64) as usize];
            input.read_exact_at(chunk, offset)?;
            // Zeros are what a hole reads as: a source that is not sparse
            // makes a sparse copy.
            if chunk.iter().any(|&byte| byte != 0) {
                output.write_all_at(chunk, offset)?;
            }
            offset += chunk.len() as u64;
        }
    }
    output.set_permissions(metadata.permissions())
}

#[cfg(unix)]
mod unix {
    use std::{fs::File, io, ops::Range, os::fd::AsRawFd};

    pub(super) fn data_ranges(file: &File, len: u64) -> io::Result<Vec<Range<u64>>> {
        let fd = file.as_raw_fd();
        let mut ranges = Vec::new();
        let mut offset = 0;
        while offset < len {
            // SAFETY: plain system calls on an open descriptor.
            let data = unsafe { libc::lseek(fd, offset as libc::off_t, libc::SEEK_DATA) };
            if data < 0 {
                let error = io::Error::last_os_error();
                // ENXIO: no data at or after `offset`.
                if error.raw_os_error() == Some(libc::ENXIO) {
                    break;
                }
                return Err(error);
            }
            // SAFETY: as above.
            let hole = unsafe { libc::lseek(fd, data, libc::SEEK_HOLE) };
            if hole < 0 {
                return Err(io::Error::last_os_error());
            }
            let (start, end) = (data as u64, (hole as u64).min(len));
            if start < end {
                ranges.push(start..end);
            }
            offset = hole as u64;
        }
        Ok(ranges)
    }
}

#[cfg(windows)]
mod windows {
    use std::{fs::File, io, ops::Range, os::windows::io::AsRawHandle, ptr};

    use windows_sys::Win32::{
        Foundation::{ERROR_INVALID_FUNCTION, ERROR_MORE_DATA, ERROR_NOT_SUPPORTED},
        Storage::FileSystem::{FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx},
        System::{
            IO::DeviceIoControl,
            Ioctl::{FILE_ALLOCATED_RANGE_BUFFER, FSCTL_QUERY_ALLOCATED_RANGES, FSCTL_SET_SPARSE},
        },
    };

    /// Marks `file` sparse. Where that is not supported the file stays as
    /// it is, which costs space and nothing else, so failure is not an
    /// error.
    pub(super) fn mark_sparse(file: &File) {
        let mut returned = 0;
        // SAFETY: an open handle; the call takes no buffers, and without an
        // OVERLAPPED on a synchronous handle returns when done.
        unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_SET_SPARSE,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                &mut returned,
                ptr::null_mut(),
            )
        };
    }

    pub(super) fn data_ranges(file: &File, len: u64) -> io::Result<Vec<Range<u64>>> {
        const EMPTY: FILE_ALLOCATED_RANGE_BUFFER = FILE_ALLOCATED_RANGE_BUFFER {
            FileOffset: 0,
            Length: 0,
        };
        let mut found = [EMPTY; 64];
        let mut ranges = Vec::<Range<u64>>::new();
        let mut offset = 0;
        while offset < len {
            let asked = FILE_ALLOCATED_RANGE_BUFFER {
                FileOffset: offset as i64,
                Length: (len - offset) as i64,
            };
            let mut returned = 0;
            // SAFETY: an open handle and buffers of the sizes given, valid
            // for the call, which is synchronous (no OVERLAPPED).
            let done = unsafe {
                DeviceIoControl(
                    file.as_raw_handle(),
                    FSCTL_QUERY_ALLOCATED_RANGES,
                    (&raw const asked).cast(),
                    size_of_val(&asked) as u32,
                    found.as_mut_ptr().cast(),
                    size_of_val(&found) as u32,
                    &mut returned,
                    ptr::null_mut(),
                )
            };
            let more = if done == 0 {
                let error = io::Error::last_os_error();
                match error.raw_os_error().map(|code| code as u32) {
                    Some(ERROR_MORE_DATA) => true,
                    // A file system that keeps no holes: all of it is data.
                    Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED) => {
                        return Ok(std::iter::once(0..len).collect());
                    }
                    _ => return Err(error),
                }
            } else {
                false
            };
            let count = returned as usize / size_of::<FILE_ALLOCATED_RANGE_BUFFER>();
            for range in &found[..count] {
                let start = (range.FileOffset as u64).max(offset);
                let end = (range.FileOffset as u64 + range.Length as u64).min(len);
                if start >= end {
                    continue;
                }
                match ranges.last_mut() {
                    Some(last) if last.end >= start => last.end = last.end.max(end),
                    _ => ranges.push(start..end),
                }
            }
            match ranges.last() {
                Some(last) if more && last.end > offset => offset = last.end,
                _ if more => return Err(io::Error::other("allocated ranges do not advance")),
                _ => break,
            }
        }
        Ok(ranges)
    }

    pub(super) fn allocated_bytes(file: &File) -> io::Result<u64> {
        let mut info = FILE_STANDARD_INFO::default();
        // SAFETY: an open handle and a buffer of the class's type and size.
        let done = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStandardInfo,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
            )
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.AllocationSize as u64)
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Write, path::PathBuf};

    use super::*;

    /// A file in the temporary directory, removed with this.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            Self(
                std::env::temp_dir()
                    .join(format!("horizon-emu-host-fs-{name}-{}", std::process::id())),
            )
        }

        fn create(&self) -> File {
            File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&self.0)
                .unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn positional_reads_are_short_at_the_end_and_fail_past_it() {
        let scratch = Scratch::new("eof");
        let file = scratch.create();
        file.write_all_at(b"0123456789", 0).unwrap();
        let mut buffer = [0xAA; 8];
        assert_eq!(file.read_at(&mut buffer, 6).unwrap(), 4);
        assert_eq!(&buffer[..4], b"6789");
        assert_eq!(file.read_at(&mut buffer, 10).unwrap(), 0);
        assert_eq!(file.read_at(&mut buffer, 1000).unwrap(), 0);
        assert_eq!(
            file.read_exact_at(&mut buffer, 6).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        file.read_exact_at(&mut buffer, 2).unwrap();
        assert_eq!(&buffer, b"23456789");
    }

    #[test]
    fn a_write_past_the_end_leaves_zeros_between() {
        let scratch = Scratch::new("gap");
        let file = scratch.create();
        file.write_all_at(b"ab", 0).unwrap();
        file.write_all_at(b"cd", 6).unwrap();
        let mut buffer = [0xAA; 8];
        file.read_exact_at(&mut buffer, 0).unwrap();
        assert_eq!(&buffer, b"ab\0\0\0\0cd");
    }

    #[test]
    fn a_positional_reader_does_not_depend_on_the_cursor() {
        let scratch = Scratch::new("cursor");
        let mut file = scratch.create();
        file.write_all(b"0123456789").unwrap();
        let mut reader = PositionalReader::new(file.try_clone().unwrap(), 2);
        let mut two = [0; 2];
        reader.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"23");
        // Moves the shared cursor on Windows.
        file.read_exact_at(&mut two, 8).unwrap();
        file.write_all_at(b"x", 0).unwrap();
        reader.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"45");
    }

    #[test]
    fn data_ranges_cover_what_was_written_and_skip_holes() {
        const LEN: u64 = 256 << 20;
        let scratch = Scratch::new("ranges");
        let file = scratch.create();
        set_len_sparse(&file, LEN).unwrap();
        assert_eq!(data_ranges(&file, LEN).unwrap(), []);
        // More pieces than one Windows query returns.
        let pieces: Vec<u64> = (0..200).map(|index| (index << 20) + 12345).collect();
        for &offset in &pieces {
            file.write_all_at(&[7; 100], offset).unwrap();
        }
        let ranges = data_ranges(&file, LEN).unwrap();
        for &offset in &pieces {
            assert!(
                ranges
                    .iter()
                    .any(|range| range.start <= offset && offset + 100 <= range.end),
                "{offset:#x} is in no range"
            );
        }
        assert!(ranges.windows(2).all(|pair| pair[0].end <= pair[1].start));
        assert!(ranges.iter().all(|range| range.end <= LEN));
        let total: u64 = ranges.iter().map(|range| range.end - range.start).sum();
        assert!(total < 64 << 20, "{total} bytes of {LEN} reported as data");
        assert!(allocated_bytes(&file).unwrap() < 64 << 20);
        // A shorter length clips.
        assert!(
            data_ranges(&file, 12345 + 10)
                .unwrap()
                .iter()
                .all(|range| range.end <= 12345 + 10)
        );
    }

    #[test]
    fn a_copy_keeps_contents_and_holes() {
        const LEN: u64 = 128 << 20;
        let source = Scratch::new("copy-source");
        let target = Scratch::new("copy-target");
        let file = source.create();
        set_len_sparse(&file, LEN).unwrap();
        file.write_all_at(b"start", 0).unwrap();
        file.write_all_at(b"end", LEN - 3).unwrap();
        for copy in [copy_sparse, copy_data] {
            copy(&source.0, &target.0).unwrap();
            let copied = File::open(&target.0).unwrap();
            assert_eq!(copied.metadata().unwrap().len(), LEN);
            let mut bytes = [0; 5];
            copied.read_exact_at(&mut bytes, 0).unwrap();
            assert_eq!(&bytes, b"start");
            copied.read_exact_at(&mut bytes, LEN - 5).unwrap();
            assert_eq!(&bytes, b"\0\0end");
            assert!(allocated_bytes(&copied).unwrap() < 32 << 20);
        }
    }
}
