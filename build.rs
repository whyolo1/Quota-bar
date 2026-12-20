fn main() {
    // 清单声明 supportedOS：分层子窗口（嵌入任务栏所需）只对声明支持 Win8+ 的程序开放。
    embed_manifest::embed_manifest(embed_manifest::new_manifest("QuotaBar"))
        .expect("embed manifest");
    println!("cargo:rerun-if-changed=build.rs");
}
