fn main() {
    println!("cargo:rerun-if-changed=assets/rebar.rc");
    println!("cargo:rerun-if-changed=assets/rebar.ico");

    embed_resource::compile("assets/rebar.rc", embed_resource::NONE)
        .manifest_required()
        .expect("Failed to embed Rebar icon");
}
