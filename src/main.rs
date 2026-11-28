#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    barflarf::run()
}

#[cfg(not(target_os = "linux"))]
fn main() {}
