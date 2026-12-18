fn main() {
    tonic_build::configure()
        .type_attribute(".", "#[derive(serde::Serialize)]")
        .compile_protos(
            &["../grpc/grpc-idl/proto/v1/Service.proto"],
            &["../grpc/grpc-idl/proto"],
        )
        .expect("initialize grpc/grpc-idl and install protoc");
}
