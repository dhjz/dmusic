// 把 app.ico 编成 Windows 资源；build.rs 跑在主机（Linux）上，看 TARGET。
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=icons/app.ico");
    let target = std::env::var("TARGET").unwrap_or_default();
    if !target.contains("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let ico = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("icons").join("app.ico");
    let rc = out.join("icon.rc");
    let res = out.join("icon.res");
    let text = format!("1 ICON \"{}\"\n", ico.to_string_lossy().replace('\\', "\\\\"));
    if std::fs::write(&rc, text).is_err() {
        return;
    }
    let gnu = ["x86_64-w64-mingw32-windres", "windres"];
    let llvm = ["llvm-rc", "llvm-rc-18", "llvm-rc-17", "llvm-rc-16"];
    let ok = gnu.iter().any(|t| {
        run(t, &["-O", "coff", "-i", rc.to_str().unwrap(), "-o", res.to_str().unwrap()])
    }) || llvm.iter().any(|t| {
        run(t, &[rc.to_str().unwrap(), "/FO", res.to_str().unwrap()])
    });
    if ok && res.exists() {
        println!("cargo:rustc-link-arg={}", res.display());
    } else if target.contains("x86_64") {
        // 工具链缺少 windres / llvm-rc 时，直接生成 x86_64 COFF .rsrc 目标文件。
        let obj = out.join("icon.o");
        if write_ico_coff(&ico, &obj).is_ok() && obj.exists() {
            println!("cargo:rustc-link-arg={}", obj.display());
        }
    }
}

fn write_ico_coff(ico_path: &std::path::Path, out_path: &std::path::Path) -> std::io::Result<()> {
    let ico = std::fs::read(ico_path)?;
    if ico.len() < 6 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "ico too short"));
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if count == 0 || ico.len() < 6 + count * 16 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid ico dir"));
    }

    // 1) 构建 GRPICONDIR + 提取每个图标图像字节
    let mut group = Vec::with_capacity(6 + count * 14);
    group.extend_from_slice(&ico[0..6]);
    let mut icons: Vec<&[u8]> = Vec::with_capacity(count);
    for i in 0..count {
        let off = 6 + i * 16;
        let entry = &ico[off..off + 16];
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let data_off = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        if data_off + size > ico.len() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "ico slice oob"));
        }
        icons.push(&ico[data_off..data_off + size]);
        group.extend_from_slice(&entry[0..12]);
        group.extend_from_slice(&((i + 1) as u16).to_le_bytes());
    }

    // 2) 构建 .rsrc 节内容：
    //    Root(2: RT_ICON=3, RT_GROUP_ICON=14)
    //    -> RT_ICON dir(count) -> count * lang dir(1)
    //    -> RT_GROUP_ICON dir(1) -> 1 * lang dir(1)
    //    -> (count + 1) * IMAGE_RESOURCE_DATA_ENTRY
    //    -> payloads (4字节对齐)
    let root_off = 0usize;
    let root_size = 16 + 2 * 8;
    let icon_dir_off = root_off + root_size;
    let icon_dir_size = 16 + count * 8;
    let group_dir_off = icon_dir_off + icon_dir_size;
    let group_dir_size = 16 + 8;
    let lang_dirs_off = group_dir_off + group_dir_size;
    let lang_dir_size = 16 + 8;
    let total_entries = count + 1;
    let data_entries_off = lang_dirs_off + total_entries * lang_dir_size;
    let payloads_off = (data_entries_off + total_entries * 16 + 3) & !3;

    let mut rsrc = Vec::new();
    let push_dir = |buf: &mut Vec<u8>, id_entries: u16| {
        buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
        buf.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
        buf.extend_from_slice(&0u16.to_le_bytes()); // MajorVersion
        buf.extend_from_slice(&0u16.to_le_bytes()); // MinorVersion
        buf.extend_from_slice(&0u16.to_le_bytes()); // NumberOfNamedEntries
        buf.extend_from_slice(&id_entries.to_le_bytes()); // NumberOfIdEntries
    };
    let push_entry = |buf: &mut Vec<u8>, id: u32, offset: u32, is_dir: bool| {
        buf.extend_from_slice(&id.to_le_bytes());
        let val = if is_dir { offset | 0x8000_0000 } else { offset };
        buf.extend_from_slice(&val.to_le_bytes());
    };

    // Root
    push_dir(&mut rsrc, 2);
    push_entry(&mut rsrc, 3, icon_dir_off as u32, true); // RT_ICON
    push_entry(&mut rsrc, 14, group_dir_off as u32, true); // RT_GROUP_ICON

    // RT_ICON dir
    push_dir(&mut rsrc, count as u16);
    for i in 0..count {
        push_entry(&mut rsrc, (i + 1) as u32, (lang_dirs_off + i * lang_dir_size) as u32, true);
    }

    // RT_GROUP_ICON dir (ID = 1)
    push_dir(&mut rsrc, 1);
    push_entry(&mut rsrc, 1, (lang_dirs_off + count * lang_dir_size) as u32, true);

    // Language dirs (0x0409)
    for i in 0..total_entries {
        push_dir(&mut rsrc, 1);
        push_entry(&mut rsrc, 0x0409, (data_entries_off + i * 16) as u32, false);
    }

    // Data entries + collect relocations
    let mut reloc_offsets = Vec::with_capacity(total_entries);
    let mut cur_payload = payloads_off;
    for img in &icons {
        reloc_offsets.push(rsrc.len() as u32);
        rsrc.extend_from_slice(&(cur_payload as u32).to_le_bytes()); // OffsetToData (relocated via ADDR32NB)
        rsrc.extend_from_slice(&(img.len() as u32).to_le_bytes()); // Size
        rsrc.extend_from_slice(&0u32.to_le_bytes()); // CodePage
        rsrc.extend_from_slice(&0u32.to_le_bytes()); // Reserved
        cur_payload = (cur_payload + img.len() + 3) & !3;
    }
    reloc_offsets.push(rsrc.len() as u32);
    rsrc.extend_from_slice(&(cur_payload as u32).to_le_bytes());
    rsrc.extend_from_slice(&(group.len() as u32).to_le_bytes());
    rsrc.extend_from_slice(&0u32.to_le_bytes());
    rsrc.extend_from_slice(&0u32.to_le_bytes());

    while rsrc.len() < payloads_off {
        rsrc.push(0);
    }
    for img in &icons {
        rsrc.extend_from_slice(img);
        while rsrc.len() % 4 != 0 {
            rsrc.push(0);
        }
    }
    rsrc.extend_from_slice(&group);
    while rsrc.len() % 4 != 0 {
        rsrc.push(0);
    }

    // 3) 组装 COFF 目标文件 (x86_64)
    let raw_off = 20u32 + 40u32;
    let reloc_off = raw_off + rsrc.len() as u32;
    let symtab_off = reloc_off + (reloc_offsets.len() as u32) * 10;

    let mut coff = Vec::with_capacity(symtab_off as usize + 18 + 4);
    // COFF File Header (20 bytes)
    coff.extend_from_slice(&0x8664u16.to_le_bytes()); // Machine: AMD64
    coff.extend_from_slice(&1u16.to_le_bytes()); // NumberOfSections
    coff.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    coff.extend_from_slice(&symtab_off.to_le_bytes()); // PointerToSymbolTable
    coff.extend_from_slice(&1u32.to_le_bytes()); // NumberOfSymbols
    coff.extend_from_slice(&0u16.to_le_bytes()); // SizeOfOptionalHeader
    coff.extend_from_slice(&0u16.to_le_bytes()); // Characteristics

    // Section Header ".rsrc" (40 bytes)
    coff.extend_from_slice(b".rsrc\0\0\0");
    coff.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    coff.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    coff.extend_from_slice(&(rsrc.len() as u32).to_le_bytes()); // SizeOfRawData
    coff.extend_from_slice(&raw_off.to_le_bytes()); // PointerToRawData
    coff.extend_from_slice(&reloc_off.to_le_bytes()); // PointerToRelocations
    coff.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    coff.extend_from_slice(&(reloc_offsets.len() as u16).to_le_bytes()); // NumberOfRelocations
    coff.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    coff.extend_from_slice(&0x4000_0040u32.to_le_bytes()); // CNT_INITIALIZED_DATA | MEM_READ

    // Section data
    coff.extend_from_slice(&rsrc);

    // Relocations (IMAGE_REL_AMD64_ADDR32NB = 3)
    for r_off in reloc_offsets {
        coff.extend_from_slice(&r_off.to_le_bytes()); // VirtualAddress
        coff.extend_from_slice(&0u32.to_le_bytes()); // SymbolTableIndex (.rsrc)
        coff.extend_from_slice(&3u16.to_le_bytes()); // Type: ADDR32NB
    }

    // Symbol table (18 bytes): ".rsrc" static section symbol
    coff.extend_from_slice(b".rsrc\0\0\0");
    coff.extend_from_slice(&0u32.to_le_bytes()); // Value
    coff.extend_from_slice(&1i16.to_le_bytes()); // SectionNumber (1-based)
    coff.extend_from_slice(&0u16.to_le_bytes()); // Type
    coff.push(3u8); // StorageClass: IMAGE_SYM_CLASS_STATIC
    coff.push(0u8); // NumberOfAuxSymbols

    // String table (empty, size = 4)
    coff.extend_from_slice(&4u32.to_le_bytes());

    std::fs::write(out_path, coff)
}

fn run(tool: &str, args: &[&str]) -> bool {
    std::process::Command::new(tool)
        .args(args)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}
