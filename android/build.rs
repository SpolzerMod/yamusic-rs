/// Имя, которое Яндекс показывает в списке устройств аккаунта.
const APP_NAME: &str = "Яндекс Музыка RS";

fn main() {
    println!("cargo:rustc-env=APP_NAME={APP_NAME}");
    // slint_build следит за app.slint, но не всегда за импортами: пересобираем на любую правку ui.
    println!("cargo:rerun-if-changed=ui");
    slint_build::compile("ui/app.slint").unwrap();
}
