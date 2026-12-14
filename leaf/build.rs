use std::env;

fn main() {
    if env::var("PROTO_GEN").is_ok() {
        let protoc = protoc_bin_vendored::protoc_bin_path().expect("protoc");
        // println!("cargo:rerun-if-changed=src/config/internal/config.proto");
        protobuf_codegen::Codegen::new()
            .protoc_path(&protoc)
            .out_dir("src/config/internal")
            .includes(["src/config/internal"])
            .inputs(["src/config/internal/config.proto"])
            .customize(
                protobuf_codegen::Customize::default()
                    .generate_accessors(false)
                    .gen_mod_rs(false)
                    .lite_runtime(true),
            )
            .run()
            .expect("Protobuf code gen failed");

        // println!("cargo:rerun-if-changed=src/config/geosite.proto");
        protobuf_codegen::Codegen::new()
            .protoc_path(&protoc)
            .out_dir("src/config")
            .includes(["src/config"])
            .inputs(["src/config/geosite.proto"])
            .customize(
                protobuf_codegen::Customize::default()
                    .generate_accessors(false)
                    .gen_mod_rs(false)
                    .lite_runtime(true),
            )
            .run()
            .expect("Protobuf code gen failed");

        protobuf_codegen::Codegen::new()
            .protoc_path(&protoc)
            .out_dir("src/app/outbound")
            .includes(["src/app/outbound"])
            .inputs(["src/app/outbound/selector_cache.proto"])
            .customize(
                protobuf_codegen::Customize::default()
                    .generate_accessors(false)
                    .gen_mod_rs(false)
                    .lite_runtime(true),
            )
            .run()
            .expect("Protobuf code gen failed");
    }

    // ROG protobuf generation
    if std::env::var("CARGO_FEATURE_OUTBOUND_ROG").is_ok()
        || std::env::var("CARGO_FEATURE_OUTBOUND_ROG_TCP").is_ok()
    {
        if std::path::Path::new("src/proxy/rog/proto/rog.proto").exists() {
            let mut config = tonic_prost_build::Config::new();
            config.bytes([
                ".moe.rikaaa0928.rog.StreamReq",
                ".moe.rikaaa0928.rog.StreamRes",
                ".moe.rikaaa0928.rog.UdpReq",
                ".moe.rikaaa0928.rog.UdpRes",
            ]);
            tonic_prost_build::configure()
                .compile_with_config(
                    config,
                    &["src/proxy/rog/proto/rog.proto"],
                    &["src/proxy/rog/proto"],
                )
                .unwrap();
        }
    }
}
