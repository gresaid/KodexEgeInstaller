fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=assets/app.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/app.ico")
        .set("ProductName", "KodexEgeInstaller")
        .set(
            "FileDescription",
            "Установка программ для ЕГЭ по информатике",
        )
        .set("OriginalFilename", "KodexEgeInstaller.exe")
        .compile()
}
