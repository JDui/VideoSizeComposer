// A console target keeps stdout/stderr available on Windows without creating a
// console window when the desktop application is launched from Explorer.
fn main() -> std::process::ExitCode {
    videosize_composer_lib::cli::run()
}
