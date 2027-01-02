# Copyright 2027 Zyvor AI Labs · https://zyvor.dev
# SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0
#
# The image of the deploy Job, the controller and the console. It holds no
# kustomize; add one and name its path in the configuration if you need it.
#
#   docker build -t <registry>/zyvor-dhruva:<version> .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock README.md ./
COPY src ./src
COPY examples ./examples
RUN cargo build --release --locked --features cli --bin dhruva

FROM debian:bookworm-slim
# ssh refuses to run for a user with no account, hence useradd.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git openssh-client \
 && useradd --uid 65532 --user-group --no-create-home --home-dir /tmp dhruva
COPY --from=build /src/target/release/dhruva /usr/local/bin/dhruva
COPY LICENSE /usr/share/doc/zyvor-dhruva/LICENSE
USER 65532:65532
ENV HOME=/tmp
ENTRYPOINT ["/usr/local/bin/dhruva"]
