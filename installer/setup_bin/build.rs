//! 编译期同时嵌入 Windows UAC/DPI/视觉样式清单与 QuickUp 高清程序图标

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=../../assets/quickup.ico");
    println!("cargo:rerun-if-changed=../../target/release/quickup.exe");
    println!("cargo:rerun-if-changed=../../target/release/quickup_index_service.exe");

    #[cfg(target_os = "windows")]
    {
        embed_resource::compile("app.rc", embed_resource::NONE)
            .manifest_optional()
            .unwrap();
        // Release 安装程序嵌入 UAC 提权/ComCtl32/高分屏清单；Debug 测试二进制免提权以支持直接 cargo test
        if std::env::var("PROFILE").as_deref() == Ok("release") {
            let manifest_path = std::env::current_dir()
                .expect("获取当前目录失败")
                .join("app.manifest");
            println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
            println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
            println!(
                "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
                manifest_path.display()
            );
        }
    }
}
