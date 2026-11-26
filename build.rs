fn main() {
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=resources/leanget.rc");
        println!("cargo:rerun-if-changed=resources/leanget.manifest.xml");
        println!("cargo:rerun-if-changed=resources/leanget.ico");

        embed_resource::compile("resources/leanget.rc", embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed Windows manifest and icon resources");
    }
}
