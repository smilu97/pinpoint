FROM rust:1.95-bookworm AS builder
RUN apt-get update -qq && apt-get install -y -qq protobuf-compiler
WORKDIR /src
COPY commons/src/main/java/com/navercorp/pinpoint/common/trace/*.java commons/src/main/java/com/navercorp/pinpoint/common/trace/
COPY alarm/alarm-core/src/main/resources/alarm/presets alarm/alarm-core/src/main/resources/alarm/presets
COPY grpc/grpc-idl/proto grpc/grpc-idl/proto
COPY lite/Cargo.* lite/build.rs lite/
COPY lite/src lite/src
COPY lite/web/dist lite/web/dist
RUN cd lite && cargo build --locked --release

FROM ubuntu:24.04
RUN apt-get update && apt-get install -y sqlite3 libcurl4t64
COPY --from=builder /src/lite/target/release/pinpoint-lite /pinpoint-lite
ENV PINPOINT_BIND=0.0.0.0 PINPOINT_DB=/data/micro.db PINPOINT_DEMO=true PINPOINT_URI_FROM_SPANS=true
ENTRYPOINT ["/pinpoint-lite"]
