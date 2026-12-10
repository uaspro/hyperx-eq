//! Zero-dependency Win32 `.res` icon compiler.
//!
//! Packs `assets/hyperx-eq.ico` into a native Win32 `.res` (`RT_ICON` + `RT_GROUP_ICON` #1) and
//! passes it directly to MSVC `link.exe` so Explorer, Start Menu, and Task Manager display the
//! multi-resolution app icon without requiring `rc.exe` or external crates.

use std::env;
use std::fs;
use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;

fn main() {
    println!("cargo:rerun-if-changed=assets/hyperx-eq.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let ico_path = PathBuf::from("assets/hyperx-eq.ico");
    let ico = fs::read(&ico_path).expect("assets/hyperx-eq.ico must exist");
    assert!(ico.len() >= 6, "ICO file too short");

    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    assert!(count > 0 && ico.len() >= 6 + count * 16, "Invalid ICO directory");

    let mut res = Vec::with_capacity(ico.len() + 512);
    // Standard 32-byte Win32 `.res` empty header
    write_res_header(&mut res, 0, 0, 0, 0, 0);

    let mut group = Vec::with_capacity(6 + count * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group.extend_from_slice(&1u16.to_le_bytes()); // idType (icon)
    group.extend_from_slice(&(count as u16).to_le_bytes()); // idCount

    for i in 0..count {
        let off = 6 + i * 16;
        let width = ico[off];
        let height = ico[off + 1];
        let color_count = ico[off + 2];
        let reserved = ico[off + 3];
        let planes = u16::from_le_bytes([ico[off + 4], ico[off + 5]]);
        let bit_count = u16::from_le_bytes([ico[off + 6], ico[off + 7]]);
        let bytes_in_res = u32::from_le_bytes([ico[off + 8], ico[off + 9], ico[off + 10], ico[off + 11]]);
        let image_offset = u32::from_le_bytes([ico[off + 12], ico[off + 13], ico[off + 14], ico[off + 15]]) as usize;

        let img = &ico[image_offset..image_offset + bytes_in_res as usize];
        let icon_id = (i + 1) as u16;

        // RT_ICON entry
        write_res_header(&mut res, bytes_in_res, RT_ICON, icon_id, 0x1010, 0x0409);
        res.extend_from_slice(img);
        pad4(&mut res);

        // GRPICONDIRENTRY (14 bytes)
        group.push(width);
        group.push(height);
        group.push(color_count);
        group.push(reserved);
        group.extend_from_slice(&planes.to_le_bytes());
        group.extend_from_slice(&bit_count.to_le_bytes());
        group.extend_from_slice(&bytes_in_res.to_le_bytes());
        group.extend_from_slice(&icon_id.to_le_bytes());
    }

    // RT_GROUP_ICON #1 (default executable icon for Explorer & Start Menu)
    write_res_header(&mut res, group.len() as u32, RT_GROUP_ICON, 1, 0x1030, 0x0409);
    res.extend_from_slice(&group);
    pad4(&mut res);

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let res_path = out_dir.join("hyperx-eq-icon.res");
    fs::write(&res_path, &res).expect("Failed to write .res file");

    println!("cargo:rustc-link-arg={}", res_path.display());
}

fn write_res_header(
    out: &mut Vec<u8>,
    data_size: u32,
    res_type: u16,
    res_name: u16,
    mem_flags: u16,
    lang_id: u16,
) {
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize (32 bytes for ordinal type + ordinal name)
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_type.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_name.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&mem_flags.to_le_bytes());
    out.extend_from_slice(&lang_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
}

fn pad4(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}
