# polarion-mcp with d2 (https://d2lang.com): ```d2 blocks in Markdown descriptions become SVG
# attachments, as mermaid blocks do. The official images do not ship d2 (tens of MB, and its PNG
# output needs a browser); this derived image adds the release binary and the renderer file
# examples/renderers/d2.toml (SVG only), selected by POLARION_RENDERERS.
#
# Built from the repository's root, on an image of polarion-mcp (built here, or pulled):
#
#   docker build -t polarion-mcp .
#   docker build -f examples/docker/d2/Dockerfile -t polarion-mcp-d2 .
#   # or on a published image:
#   docker build -f examples/docker/d2/Dockerfile --build-arg BASE_IMAGE=<namespace>/polarion-mcp:latest \
#     -t polarion-mcp-d2 .
#   docker run --rm -p 127.0.0.1:8787:8787 -e POLARION_URL=... -e POLARION_TOKEN=... \
#     -e POLARION_PROJECT=MYPROJECT -e POLARION_WRITE_PROJECTS=MYPROJECT \
#     -e POLARION_MCP_AUTH_TOKEN=<16+ characters> polarion-mcp-d2
#
# Everything else is the base image's: the profiles, the entry point, the non-root user (d2 runs
# as it, in a fresh folder below /tmp for each diagram). A renderer file of your own: mount it and
# set POLARION_RENDERERS to its path; a missing d2 or a broken file stops the server at startup.
#
# d2 renders sources the MCP clients write, with the rights of the server: give the container
# no mounts it does not need, and let its network reach the Polarion server only (an egress rule
# or a proxy), so a diagram cannot make it fetch other URLs. See "Security" in docs/markdown.md.

# The image to extend: the polarion-mcp image (target `mcp` of the repository's Dockerfile).
ARG BASE_IMAGE=polarion-mcp
# Where the Debian image of the download stage comes from (a mirror, as for the main Dockerfile).
ARG BASE_REGISTRY=docker.io/library
ARG DEBIAN_RELEASE=bookworm

FROM ${BASE_REGISTRY}/debian:${DEBIAN_RELEASE}-slim AS d2
# The d2 release, and the SHA-256 of its archive (d2-v<version>-linux-<arch>.tar.gz, from the
# release page): set it to pin the download; empty, the archive is not checked.
ARG D2_VERSION=0.7.1
ARG D2_SHA256=
# amd64 or arm64, set by BuildKit from --platform.
ARG TARGETARCH
USER root
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
RUN set -eu; \
    archive="d2-v${D2_VERSION}-linux-${TARGETARCH:-amd64}.tar.gz"; \
    curl -fsSL -o "/tmp/$archive" \
        "https://github.com/terrastruct/d2/releases/download/v${D2_VERSION}/$archive"; \
    if [ -n "$D2_SHA256" ]; then echo "$D2_SHA256  /tmp/$archive" | sha256sum -c -; fi; \
    mkdir /tmp/d2; \
    tar -xzf "/tmp/$archive" -C /tmp/d2; \
    install -m 755 "$(find /tmp/d2 -type f -path '*/bin/d2' | head -n 1)" /usr/local/bin/d2; \
    /usr/local/bin/d2 --version

FROM ${BASE_IMAGE}
COPY --from=d2 /usr/local/bin/d2 /usr/local/bin/d2
COPY examples/renderers/d2.toml /etc/polarion/renderers/d2.toml
# `command = "d2"` in the file is found on PATH (/usr/local/bin) when the server starts.
ENV POLARION_RENDERERS=/etc/polarion/renderers/d2.toml
