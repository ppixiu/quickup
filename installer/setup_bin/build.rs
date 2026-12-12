//! 编译期嵌入 Windows UAC `requireAdministrator` 清单，双击安装程序自动请求管理员权限

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=../../target/release/quickup.exe");
    println!("cargo:rerun-if-changed=../../target/release/quickup_index_service.exe");

    #[cfg(target_os = "windows")]
    {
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
