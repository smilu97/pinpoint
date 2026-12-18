fn main() {
    println!("cargo:rerun-if-changed=web/dist");
    let mut entries = String::from("match path {");
    assets(std::path::Path::new("web/dist"), &mut entries);
    entries.push_str("_ => None }");
    std::fs::write(
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("assets.rs"),
        entries,
    )
    .unwrap();
    tonic_build::configure()
        .type_attribute(".", "#[derive(serde::Serialize)]")
        .compile_protos(
            &["../grpc/grpc-idl/proto/v1/Service.proto"],
            &["../grpc/grpc-idl/proto"],
        )
        .expect("initialize grpc/grpc-idl and install protoc");
}

fn assets(dir: &std::path::Path, entries: &mut String) {
    for entry in std::fs::read_dir(dir).expect("run node web/build.mjs first") {
        let path = entry.unwrap().path();
        if path.ends_with("inspector.json") {
            continue;
        }
        if path.is_dir() {
            assets(&path, entries);
            continue;
        }
        let mime = match path.extension().and_then(|e| e.to_str()) {
            Some("html") => "text/html; charset=utf-8",
            Some("js") => "text/javascript",
            Some("css") => "text/css",
            Some("png") => "image/png",
            Some("ico") => "image/x-icon",
            Some("br" | "gz") => continue,
            _ => "application/octet-stream",
        };
        let url = format!("/{}", path.strip_prefix("web/dist").unwrap().display());
        entries.push_str(&format!(
            "{url:?} => Some(({mime:?}, include_bytes!({:?}))),\n",
            path.canonicalize().unwrap()
        ));
    }
}
