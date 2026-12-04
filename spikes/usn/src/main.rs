//! Spike #8: can a normal (non-administrator) process read the NTFS change journal, and do NTFS file
//! IDs survive renames and moves? Run without elevation:
//!   spike-usn
//! It creates, renames, moves, edits and deletes files in temporary folders on C: and E:, replays the
//! journal from the position saved before, and prints what it saw.

use std::path::{Path, PathBuf};

use windows::core::{Result, HSTRING};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Ioctl::*;
use windows::Win32::System::IO::DeviceIoControl;

/// Try the ways a normal user can get a handle for journal queries; return the first that works.
fn open_volume(letter: char) -> Result<HANDLE> {
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const GENERIC_READ: u32 = 0x8000_0000;
    let tries: [(String, u32, FILE_FLAGS_AND_ATTRIBUTES, &str); 5] = [
        (format!(r"\\.\{letter}:"), 0, FILE_FLAGS_AND_ATTRIBUTES(0), "volume, no access"),
        (format!(r"\\.\{letter}:"), FILE_READ_ATTRIBUTES, FILE_FLAGS_AND_ATTRIBUTES(0), "volume, read-attributes"),
        (format!(r"{letter}:\"), FILE_READ_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS, "root folder, read-attributes"),
        (format!(r"{letter}:\"), GENERIC_READ, FILE_FLAG_BACKUP_SEMANTICS, "root folder, read"),
        (format!(r"\\.\{letter}:"), GENERIC_READ, FILE_FLAGS_AND_ATTRIBUTES(0), "volume, read (needs admin)"),
    ];
    let mut last = None;
    for (path, access, flags, label) in tries {
        let h = unsafe { CreateFileW(&HSTRING::from(path), access, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, None, OPEN_EXISTING, flags, None) };
        match h {
            Ok(h) => match query(h) {
                Ok(_) => {
                    println!("{letter}: journal handle via {label}");
                    return Ok(h);
                }
                Err(e) => {
                    println!("{letter}: {label}: open ok, query failed: {}", e.message());
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    last = Some(e);
                }
            },
            Err(e) => {
                println!("{letter}: {label}: open failed: {}", e.message());
                last = Some(e);
            }
        }
    }
    Err(last.unwrap())
}

fn query(vol: HANDLE) -> Result<USN_JOURNAL_DATA_V1> {
    let mut data = USN_JOURNAL_DATA_V1::default();
    let mut got = 0u32;
    unsafe {
        DeviceIoControl(
            vol,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some(&mut data as *mut _ as _),
            std::mem::size_of::<USN_JOURNAL_DATA_V1>() as u32,
            Some(&mut got),
            None,
        )?;
    }
    Ok(data)
}

struct Rec {
    usn: i64,
    file_id: u64,
    parent_id: u64,
    reason: u32,
    name: String,
}

/// Read every record from `start` to the end of the journal (unprivileged variant).
fn read_since(vol: HANDLE, journal_id: u64, start: i64) -> Result<Vec<Rec>> {
    let mut out = Vec::new();
    let mut next = start;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let req = READ_USN_JOURNAL_DATA_V1 {
            StartUsn: next,
            ReasonMask: u32::MAX,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: 0,
            UsnJournalID: journal_id,
            MinMajorVersion: 2,
            MaxMajorVersion: 2,
        };
        let mut got = 0u32;
        unsafe {
            DeviceIoControl(
                vol,
                FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                Some(&req as *const _ as _),
                std::mem::size_of::<READ_USN_JOURNAL_DATA_V1>() as u32,
                Some(buf.as_mut_ptr() as _),
                buf.len() as u32,
                Some(&mut got),
                None,
            )?;
        }
        if got <= 8 {
            break;
        }
        let new_next = i64::from_le_bytes(buf[0..8].try_into().unwrap());
        let mut off = 8usize;
        while off < got as usize {
            let rec = unsafe { &*(buf.as_ptr().add(off) as *const USN_RECORD_V2) };
            let name_ptr = unsafe { buf.as_ptr().add(off + rec.FileNameOffset as usize) as *const u16 };
            let name = unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(name_ptr, rec.FileNameLength as usize / 2)) };
            out.push(Rec { usn: rec.Usn, file_id: rec.FileReferenceNumber, parent_id: rec.ParentFileReferenceNumber, reason: rec.Reason, name });
            off += rec.RecordLength as usize;
        }
        if new_next == next {
            break;
        }
        next = new_next;
    }
    Ok(out)
}

fn file_id(path: &Path) -> Option<(u64, u128)> {
    unsafe {
        let h = CreateFileW(
            &HSTRING::from(path.as_os_str()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?;
        let mut info = FILE_ID_INFO::default();
        let r = GetFileInformationByHandleEx(h, FileIdInfo, &mut info as *mut _ as _, std::mem::size_of::<FILE_ID_INFO>() as u32);
        let _ = CloseHandle(h);
        r.ok()?;
        Some((info.VolumeSerialNumber, u128::from_le_bytes(info.FileId.Identifier)))
    }
}

fn reasons(r: u32) -> String {
    let names = [
        (USN_REASON_FILE_CREATE, "create"),
        (USN_REASON_FILE_DELETE, "delete"),
        (USN_REASON_RENAME_OLD_NAME, "rename-from"),
        (USN_REASON_RENAME_NEW_NAME, "rename-to"),
        (USN_REASON_DATA_EXTEND, "extend"),
        (USN_REASON_DATA_OVERWRITE, "overwrite"),
        (USN_REASON_DATA_TRUNCATION, "truncate"),
        (USN_REASON_CLOSE, "close"),
        (USN_REASON_BASIC_INFO_CHANGE, "attrs"),
    ];
    names.iter().filter(|(m, _)| r & m != 0).map(|(_, n)| *n).collect::<Vec<_>>().join("+")
}

fn main() -> Result<()> {
    let tag = format!("lumita-usn-{}", std::process::id());
    let dir_c = std::env::temp_dir().join(&tag);
    let dir_e = PathBuf::from(format!(r"E:\{tag}"));
    let mut state = Vec::new();
    for (letter, dir) in [('C', &dir_c), ('E', &dir_e)] {
        let vol = open_volume(letter)?;
        let j = query(vol)?;
        println!("{letter}: journal {:#x}, next USN {}, oldest kept USN {}", j.UsnJournalID, j.NextUsn, j.LowestValidUsn);
        std::fs::create_dir_all(dir).unwrap();
        state.push((letter, vol, j));
    }

    // Changes "while Lumita is closed".
    let a = dir_c.join("IMG_0001.jpg");
    std::fs::write(&a, b"photo one").unwrap();
    let id_created = file_id(&a);
    let renamed = dir_c.join("Beach.jpg");
    std::fs::rename(&a, &renamed).unwrap();
    let id_renamed = file_id(&renamed);
    let sub = dir_c.join("Album");
    std::fs::create_dir_all(&sub).unwrap();
    let moved = sub.join("Beach.jpg");
    std::fs::rename(&renamed, &moved).unwrap();
    let id_moved = file_id(&moved);
    std::fs::write(&moved, b"photo one, edited in place").unwrap();
    let id_edited = file_id(&moved);
    let b = dir_c.join("IMG_0002.jpg");
    std::fs::write(&b, b"photo two").unwrap();
    std::fs::remove_file(&b).unwrap();
    // Cross-volume move (C: -> E:) is a copy + delete under the hood.
    let c = dir_c.join("IMG_0003.jpg");
    std::fs::write(&c, b"photo three").unwrap();
    let id_c_before = file_id(&c);
    let c_on_e = dir_e.join("IMG_0003.jpg");
    std::fs::copy(&c, &c_on_e).unwrap();
    std::fs::remove_file(&c).unwrap();
    let id_c_after = file_id(&c_on_e);

    println!("\nNTFS file ID (volume serial, id):");
    println!("  created            {id_created:x?}");
    println!("  renamed            {id_renamed:x?}  same: {}", id_created == id_renamed);
    println!("  moved to subfolder {id_moved:x?}  same: {}", id_created == id_moved);
    println!("  edited in place    {id_edited:x?}  same: {}", id_created == id_edited);
    println!("  C: -> E: move      {id_c_before:x?} -> {id_c_after:x?}  same: {}", id_c_before == id_c_after);

    for (letter, vol, j) in &state {
        let t = std::time::Instant::now();
        let recs = read_since(*vol, j.UsnJournalID, j.NextUsn)?;
        let ours: Vec<&Rec> = if std::env::var("ALL").is_ok() { recs.iter().collect() } else { recs.iter().filter(|r| r.name.starts_with("IMG_") || r.name == "Beach.jpg" || r.name == "Album" || r.name.starts_with("lumita-usn")).collect() };
        println!("\n{letter}: replayed {} journal records since the saved position in {:.1} ms; ours:", recs.len(), t.elapsed().as_secs_f64() * 1000.0);
        let mut last = (0u64, String::new());
        for r in ours {
            let line = format!("{:<14} id {:#018x} parent {:#018x} {}", r.name, r.file_id, r.parent_id, reasons(r.reason));
            if (r.file_id, line.clone()) != last {
                println!("  usn {:>12} {line}", r.usn);
            }
            last = (r.file_id, line);
        }
        unsafe {
            let _ = CloseHandle(*vol);
        }
    }
    let _ = std::fs::remove_dir_all(&dir_c);
    let _ = std::fs::remove_dir_all(&dir_e);
    Ok(())
}
