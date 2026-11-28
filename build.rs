fn main() {
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=resources/leanget.rc");
        println!("cargo:rerun-if-changed=resources/leanget.manifest.xml");
        println!("cargo:rerun-if-changed=resources/leanget.ico");

        embed_resource::compile("resources/leanget.rc", embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed Windows manifest and icon resources");

        // DLL planting guard: resolve the static imports (dwmapi, dxgi, d3d11, dcomp, ...) from
        // System32 only (LOAD_LIBRARY_SEARCH_SYSTEM32), never from the exe's own folder, which for
        // a downloaded portable copy is usually the Downloads folder.
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
}
