FROM node:22-bookworm-slim@sha256:bb1bfa8eeb0ecbb463fc52f1b689d147b73f53cc57ab6cf0d22eb27504e27070 AS node
FROM rust:1.98-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e

COPY --from=node /usr/local/bin/node /usr/local/bin/
COPY --from=node /usr/local/lib/node_modules/npm /usr/local/lib/node_modules/npm
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
    && apt-get update \
    && apt-get install -y --no-install-recommends python3.11-dev python3.11-venv \
    && rm -rf /var/lib/apt/lists/* \
    && rustup component add rustfmt clippy \
    && chmod -R go-w "$RUSTUP_HOME" "$CARGO_HOME" \
    && useradd --create-home --shell /bin/bash developer

# Use the image's exact patch release, not an automatic rustup channel download.
ENV RUSTUP_TOOLCHAIN=$RUST_VERSION CARGO_HOME=/home/developer/.cargo VIRTUAL_ENV=/home/developer/.venv
ENV PATH="$VIRTUAL_ENV/bin:$CARGO_HOME/bin:$PATH"
USER developer
RUN python3.11 -m venv "$VIRTUAL_ENV" && python -m pip install --no-cache-dir maturin==1.16.0
