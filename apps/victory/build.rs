// Export the D3D12 Agility SDK symbols from victory.exe (see `D3D12SDKVersion` in main.rs).
fn main() {
    println!("cargo:rustc-link-arg-bin=victory=/EXPORT:D3D12SDKVersion,DATA");
    println!("cargo:rustc-link-arg-bin=victory=/EXPORT:D3D12SDKPath,DATA");
}
