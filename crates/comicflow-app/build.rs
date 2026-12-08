fn main() {
    #[cfg(windows)]
    {
        let mut resource = winres::WindowsResource::new();
        resource.set_icon("assets/icon.ico");
        resource.set_manifest_file("comicflow.manifest");
        resource.set("ProductName", "ComicFlow");
        resource.set("FileDescription", "ComicFlow image and comic viewer");
        resource.set("CompanyName", "ComicFlow");
        resource.set("LegalCopyright", "MIT");
        if let Err(error) = resource.compile() {
            println!("cargo:warning=Windows resources were not compiled: {error}");
        }
    }
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=comicflow.manifest");
}
