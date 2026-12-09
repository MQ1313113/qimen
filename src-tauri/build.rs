use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    embed_packs();
    tauri_build::build()
}

/// 把 `packs/` 下的内置部署包编进程序里（生成一张「相对路径 → 文件内容」的表）。
/// 运行时再释放到应用数据目录：开发、测试、两个平台的安装包都是同一条路，不依赖资源目录在哪。
fn embed_packs() {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name == ".DS_Store" || name.starts_with("._") {
                continue;
            }
            if p.is_dir() {
                walk(&p, out);
            } else if p.is_file() {
                out.push(p);
            }
        }
    }
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("packs");
    println!("cargo:rerun-if-changed=packs");
    let mut files = Vec::new();
    walk(&root, &mut files);
    files.sort();
    // rerun-if-changed 盯的是目录本身的修改时间：目录里已有的文件被改（内容变了）时目录的时间不变，
    // 不逐个列出来 cargo 就不会重新跑，编进去的还是旧内容（2026-12-09 改了 MinIO 的默认端口，
    // 开发版重启后应用里还是 9000）
    for f in &files {
        println!("cargo:rerun-if-changed={}", f.display());
    }
    let mut code = String::from("/// 内置部署包的全部文件：（包内相对路径，用 / 分隔；内容）\npub static BUILTIN_PACKS: &[(&str, &[u8])] = &[\n");
    for f in &files {
        let rel = f.strip_prefix(&root).unwrap().components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        writeln!(code, "    ({rel:?}, include_bytes!({:?})),", f.to_string_lossy()).unwrap();
    }
    code.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("builtin_packs.rs");
    std::fs::write(out, code).unwrap();
}
