use std::{env, fs, path::PathBuf};

fn main() {
    // 清单声明 supportedOS：分层子窗口（嵌入任务栏所需）只对声明支持 Win8+ 的程序开放。
    embed_manifest::embed_manifest(embed_manifest::new_manifest("QuotaBar"))
        .expect("embed manifest");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    // 图标直接写成 COFF 目标文件，不依赖 windres。只在 GNU x64 工具链上验证过，其他目标不带图标。
    if env::var("TARGET").as_deref() == Ok("x86_64-pc-windows-gnu") {
        let ico = fs::read("assets/icon.ico").expect("read icon");
        let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("icon.o");
        fs::write(&path, coff(&resources(&ico))).expect("write icon object");
        println!("cargo:rustc-link-arg-bins={}", path.display());
    }
}

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;

/// 把 .ico 拆成资源：每个尺寸一个 RT_ICON，外加一个 ID 为 1 的 RT_GROUP_ICON。
fn resources(ico: &[u8]) -> Vec<(u32, Vec<Vec<u8>>)> {
    let u32_at = |i: usize| u32::from_le_bytes(ico[i..i + 4].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    let mut group = ico[..6].to_vec();
    let mut icons = Vec::new();
    for i in 0..count {
        let entry = 6 + 16 * i as usize;
        let (size, offset) = (u32_at(entry + 8), u32_at(entry + 12));
        icons.push(ico[offset..offset + size].to_vec());
        // 与 .ico 的目录项相同，只是把文件偏移换成资源 ID。
        group.extend(&ico[entry..entry + 12]);
        group.extend((i + 1).to_le_bytes());
    }
    vec![(RT_ICON, icons), (RT_GROUP_ICON, vec![group])]
}

/// 只含一个 .rsrc 节的 x64 COFF 目标文件。目录共三级：类型 → ID → 语言。
fn coff(types: &[(u32, Vec<Vec<u8>>)]) -> Vec<u8> {
    const SUBDIR: u32 = 0x8000_0000;
    let table = |out: &mut Vec<u8>, entries: usize| {
        out.extend([0; 14]);
        out.extend((entries as u16).to_le_bytes());
    };
    let entry = |out: &mut Vec<u8>, id: u32, offset: u32| {
        out.extend(id.to_le_bytes());
        out.extend(offset.to_le_bytes());
    };
    let total: u32 = types.iter().map(|(_, items)| items.len() as u32).sum();
    let ids_start = 16 + 8 * types.len() as u32;
    let langs_start = ids_start + 16 * types.len() as u32 + 8 * total;
    let data_entries = langs_start + 24 * total;

    let (mut root, mut ids, mut langs) = (Vec::new(), Vec::new(), Vec::new());
    table(&mut root, types.len());
    let mut n = 0;
    for (kind, items) in types {
        entry(&mut root, *kind, (ids_start + ids.len() as u32) | SUBDIR);
        table(&mut ids, items.len());
        for i in 0..items.len() as u32 {
            entry(&mut ids, i + 1, (langs_start + 24 * n) | SUBDIR);
            table(&mut langs, 1);
            entry(&mut langs, 1033, data_entries + 16 * n);
            n += 1;
        }
    }
    let mut section = [root, ids, langs].concat();
    let mut data = Vec::new();
    let mut relocations = Vec::new();
    for item in types.iter().flat_map(|(_, items)| items) {
        relocations.extend((section.len() as u32).to_le_bytes());
        relocations.extend(0u32.to_le_bytes()); // 符号 0：.rsrc 节
        relocations.extend(3u16.to_le_bytes()); // IMAGE_REL_AMD64_ADDR32NB
        section.extend((data_entries + 16 * total + data.len() as u32).to_le_bytes());
        section.extend((item.len() as u32).to_le_bytes());
        section.extend([0; 8]);
        data.extend(item);
        data.resize(data.len().next_multiple_of(8), 0);
    }
    section.extend(data);

    let size = section.len() as u32;
    let mut out = Vec::new();
    // 文件头
    out.extend(0x8664u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend((60 + size + relocations.len() as u32).to_le_bytes()); // 符号表位置
    out.extend(1u32.to_le_bytes());
    out.extend([0; 4]);
    // 节头
    out.extend(b".rsrc\0\0\0");
    out.extend([0; 8]);
    out.extend(size.to_le_bytes());
    out.extend(60u32.to_le_bytes());
    out.extend((60 + size).to_le_bytes());
    out.extend([0; 4]);
    out.extend((total as u16).to_le_bytes());
    out.extend([0; 2]);
    out.extend(0xC030_0040u32.to_le_bytes());
    out.extend(section);
    out.extend(relocations);
    // 符号表与空字符串表
    out.extend(b".rsrc\0\0\0");
    out.extend(0u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend([0, 0, 3, 0]);
    out.extend(4u32.to_le_bytes());
    out
}
