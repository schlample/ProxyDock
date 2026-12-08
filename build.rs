use std::env;
use std::fs;
use std::path::PathBuf;

fn align8(v: &mut Vec<u8>) {
    while v.len() % 8 != 0 {
        v.push(0);
    }
}

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon.png");

    let ico_path = PathBuf::from("assets/icon.ico");
    if !ico_path.exists() {
        return;
    }
    let ico = fs::read(&ico_path).expect("read assets/icon.ico");
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;

    let mut payloads: Vec<Vec<u8>> = Vec::with_capacity(count + 1);
    let mut grp_dir: Vec<u8> = Vec::with_capacity(6 + count * 14);
    grp_dir.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    grp_dir.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (ICON)
    grp_dir.extend_from_slice(&(count as u16).to_le_bytes()); // idCount

    for i in 0..count {
        let base = 6 + i * 16;
        let size = u32::from_le_bytes([
            ico[base + 8],
            ico[base + 9],
            ico[base + 10],
            ico[base + 11],
        ]) as usize;
        let offset = u32::from_le_bytes([
            ico[base + 12],
            ico[base + 13],
            ico[base + 14],
            ico[base + 15],
        ]) as usize;
        payloads.push(ico[offset..offset + size].to_vec());

        // 14-byte GRPICONDIRENTRY: first 12 bytes from ICONDIRENTRY + u16 resource ID (1-based)
        grp_dir.extend_from_slice(&ico[base..base + 12]);
        grp_dir.extend_from_slice(&((i + 1) as u16).to_le_bytes());
    }
    payloads.push(grp_dir);

    let total_items = count + 1;

    // Layout inside .rsrc section:
    // 1. Level 1 Directory (Type): 16 + 2 * 8 = 32 bytes (offset 0)
    // 2. Level 2 Directory for RT_ICON (3): 16 + count * 8 bytes
    // 3. Level 2 Directory for RT_GROUP_ICON (14): 16 + 1 * 8 = 24 bytes
    // 4. Level 3 Directories (Language): total_items * 24 bytes
    // 5. IMAGE_RESOURCE_DATA_ENTRY array: total_items * 16 bytes
    // 6. Payloads (each 8-byte aligned)
    let l1_off = 0u32;
    let l2_icon_off = 32u32;
    let l2_grp_off = l2_icon_off + 16 + (count as u32) * 8;
    let l3_base_off = l2_grp_off + 24;
    let data_entries_off = l3_base_off + (total_items as u32) * 24;
    let payloads_base_off = data_entries_off + (total_items as u32) * 16;

    let mut rsrc = Vec::new();

    // 1. Level 1 (Type Directory: RT_ICON = 3, RT_GROUP_ICON = 14)
    let _ = l1_off;
    push_dir_header(&mut rsrc, 2);
    push_dir_entry(&mut rsrc, 3, true, l2_icon_off);
    push_dir_entry(&mut rsrc, 14, true, l2_grp_off);

    // 2. Level 2 (RT_ICON IDs 1..=count)
    assert_eq!(rsrc.len() as u32, l2_icon_off);
    push_dir_header(&mut rsrc, count as u16);
    for i in 0..count {
        let l3_off = l3_base_off + (i as u32) * 24;
        push_dir_entry(&mut rsrc, (i + 1) as u32, true, l3_off);
    }

    // 3. Level 2 (RT_GROUP_ICON ID 1)
    assert_eq!(rsrc.len() as u32, l2_grp_off);
    push_dir_header(&mut rsrc, 1);
    let grp_l3_off = l3_base_off + (count as u32) * 24;
    push_dir_entry(&mut rsrc, 1, true, grp_l3_off);

    // 4. Level 3 (Language 0x0409 for each item)
    assert_eq!(rsrc.len() as u32, l3_base_off);
    for k in 0..total_items {
        push_dir_header(&mut rsrc, 1);
        let de_off = data_entries_off + (k as u32) * 16;
        push_dir_entry(&mut rsrc, 0x0409, false, de_off);
    }

    // Pre-calculate payload offsets
    let mut payload_blob = Vec::new();
    let mut payload_offsets = Vec::with_capacity(total_items);
    for p in &payloads {
        align8(&mut payload_blob);
        payload_offsets.push(payloads_base_off + payload_blob.len() as u32);
        payload_blob.extend_from_slice(p);
    }
    align8(&mut payload_blob);

    // 5. IMAGE_RESOURCE_DATA_ENTRY array
    assert_eq!(rsrc.len() as u32, data_entries_off);
    let mut reloc_offsets = Vec::with_capacity(total_items);
    for k in 0..total_items {
        reloc_offsets.push(rsrc.len() as u32);
        rsrc.extend_from_slice(&payload_offsets[k].to_le_bytes()); // OffsetToData (relocated by ADDR32NB)
        rsrc.extend_from_slice(&(payloads[k].len() as u32).to_le_bytes()); // Size
        rsrc.extend_from_slice(&0u32.to_le_bytes()); // CodePage
        rsrc.extend_from_slice(&0u32.to_le_bytes()); // Reserved
    }

    // 6. Append payloads
    assert_eq!(rsrc.len() as u32, payloads_base_off);
    rsrc.extend_from_slice(&payload_blob);

    // Build COFF Object (.o)
    let mut coff = Vec::new();
    let raw_data_ptr = 20u32 + 40u32; // Header (20) + 1 Section Header (40)
    let raw_data_size = rsrc.len() as u32;
    let reloc_ptr = raw_data_ptr + raw_data_size;
    let num_relocs = reloc_offsets.len() as u16;
    let symtab_ptr = reloc_ptr + (num_relocs as u32) * 10;

    // COFF File Header (20 bytes)
    coff.extend_from_slice(&0x8664u16.to_le_bytes()); // Machine = AMD64
    coff.extend_from_slice(&1u16.to_le_bytes()); // NumberOfSections = 1
    coff.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    coff.extend_from_slice(&symtab_ptr.to_le_bytes()); // PointerToSymbolTable
    coff.extend_from_slice(&1u32.to_le_bytes()); // NumberOfSymbols = 1
    coff.extend_from_slice(&0u16.to_le_bytes()); // SizeOfOptionalHeader = 0
    coff.extend_from_slice(&0u16.to_le_bytes()); // Characteristics = 0

    // Section Header (40 bytes)
    coff.extend_from_slice(b".rsrc\0\0\0"); // Name (8 bytes)
    coff.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    coff.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    coff.extend_from_slice(&raw_data_size.to_le_bytes()); // SizeOfRawData
    coff.extend_from_slice(&raw_data_ptr.to_le_bytes()); // PointerToRawData
    coff.extend_from_slice(&reloc_ptr.to_le_bytes()); // PointerToRelocations
    coff.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    coff.extend_from_slice(&num_relocs.to_le_bytes()); // NumberOfRelocations
    coff.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    coff.extend_from_slice(&0x40000040u32.to_le_bytes()); // Characteristics: INITIALIZED_DATA | MEM_READ

    // Section Raw Data
    coff.extend_from_slice(&rsrc);

    // Relocations (10 bytes each: VirtualAddress(4), SymbolTableIndex(4), Type(2) = IMAGE_REL_AMD64_ADDR32NB(3))
    for roff in reloc_offsets {
        coff.extend_from_slice(&roff.to_le_bytes());
        coff.extend_from_slice(&0u32.to_le_bytes()); // symbol index 0 (.rsrc)
        coff.extend_from_slice(&3u16.to_le_bytes()); // IMAGE_REL_AMD64_ADDR32NB = 3
    }

    // Symbol Table (1 symbol, 18 bytes)
    coff.extend_from_slice(b".rsrc\0\0\0"); // Name
    coff.extend_from_slice(&0u32.to_le_bytes()); // Value = 0
    coff.extend_from_slice(&1i16.to_le_bytes()); // SectionNumber = 1
    coff.extend_from_slice(&0u16.to_le_bytes()); // Type = 0
    coff.extend_from_slice(&3u8.to_le_bytes()); // StorageClass = STATIC (3)
    coff.extend_from_slice(&0u8.to_le_bytes()); // NumberOfAuxSymbols = 0

    // String Table (empty = 4 bytes length)
    coff.extend_from_slice(&4u32.to_le_bytes());

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let obj_path = out_dir.join("icon_res.o");
    fs::write(&obj_path, &coff).expect("write icon_res.o");

    println!("cargo:rustc-link-arg-bins={}", obj_path.display());
}

fn push_dir_header(buf: &mut Vec<u8>, id_entries: u16) {
    buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    buf.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    buf.extend_from_slice(&0u16.to_le_bytes()); // MajorVersion
    buf.extend_from_slice(&0u16.to_le_bytes()); // MinorVersion
    buf.extend_from_slice(&0u16.to_le_bytes()); // NumberOfNamedEntries
    buf.extend_from_slice(&id_entries.to_le_bytes()); // NumberOfIdEntries
}

fn push_dir_entry(buf: &mut Vec<u8>, id: u32, is_subdir: bool, offset: u32) {
    buf.extend_from_slice(&id.to_le_bytes());
    let off = if is_subdir {
        offset | 0x8000_0000
    } else {
        offset
    };
    buf.extend_from_slice(&off.to_le_bytes());
}
