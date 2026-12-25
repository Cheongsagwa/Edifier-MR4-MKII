fn main() {
    slint_build::compile("ui/app.slint").expect("slint 컴파일 실패");
    // 탐색기와 Windows 시작 앱 목록에 보이는 이름과 아이콘
    println!("cargo:rerun-if-changed=assets/app.ico");
    let mut exe = winresource::WindowsResource::new();
    exe.set_icon("assets/app.ico").set("FileDescription", "MR4 MKII").set("ProductName", "MR4 MKII");
    exe.compile().expect("아이콘 넣기 실패");
}
