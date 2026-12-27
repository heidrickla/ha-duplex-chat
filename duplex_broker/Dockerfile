# The Python packages are put together on the build machine's own platform, from the wheels published for the
# target, so nothing is installed under emulation. Dependencies come first: a source change keeps their layer.
FROM --platform=$BUILDPLATFORM python:3.14.11-alpine3.24@sha256:648478d95d4e8bc6962522ad90027fbef3ffce2cfe17f964138dfab8f2c5b6c7 AS site

SHELL ["/bin/ash", "-o", "pipefail", "-c"]
WORKDIR /src
COPY pyproject.toml ./
ARG BUILD_ARCH=amd64
RUN python3 -c "import tomllib; print(*tomllib.load(open('pyproject.toml', 'rb'))['project']['dependencies'], sep='\n')" > /deps.txt \
 && arch="$([ "$BUILD_ARCH" = aarch64 ] && echo aarch64 || echo x86_64)" \
 && pip install --no-cache-dir --root-user-action ignore --only-binary=:all: --target /site \
      --platform "musllinux_1_2_$arch" --platform "musllinux_1_1_$arch" -r /deps.txt
COPY src ./src
RUN pip install --no-cache-dir --root-user-action ignore --no-deps --target /site . \
 && rm -rf /site/bin

# Home Assistant's base image is published for amd64 and arm64 under one tag; the build's
# platform picks the matching one. Tag and index digest pinned.
FROM ghcr.io/home-assistant/base:3.24@sha256:5021aac8a4b7f2a1397e23a9749dfe9f736463ffa471df6b200216c68d530fe6

SHELL ["/bin/ash", "-o", "pipefail", "-c"]

ARG BUILD_ARCH=amd64

# The base image pins its Alpine release; packages follow it.
# hadolint ignore=DL3018
RUN apk add --no-cache python3 py3-pip jq

WORKDIR /opt/duplex_broker
COPY --from=site /site /opt/venv/lib/python3.14/site-packages
RUN python3 -m venv --without-pip /opt/venv \
 && /opt/venv/bin/python -c "import duplex_broker, duplex_broker.__main__; print(duplex_broker.__version__)"

COPY run.sh /run.sh
RUN chmod +x /run.sh

ENV PYTHONUNBUFFERED=1

# The Supervisor restarts the add-on when this fails.
HEALTHCHECK --interval=30s --timeout=10s --start-period=30s --retries=3 \
    CMD ["python3", "-c", "import urllib.request; urllib.request.urlopen('http://127.0.0.1:8790/health', timeout=5)"]

CMD ["/run.sh"]

ARG BUILD_DATE
ARG BUILD_DESCRIPTION
ARG BUILD_NAME
ARG BUILD_REF
ARG BUILD_REPOSITORY
ARG BUILD_VERSION
LABEL \
    io.hass.name="${BUILD_NAME}" \
    io.hass.description="${BUILD_DESCRIPTION}" \
    io.hass.arch="${BUILD_ARCH}" \
    io.hass.type="addon" \
    io.hass.version="${BUILD_VERSION}" \
    maintainer="Lewis Heidrick" \
    org.opencontainers.image.title="${BUILD_NAME}" \
    org.opencontainers.image.description="${BUILD_DESCRIPTION}" \
    org.opencontainers.image.vendor="Lewis Heidrick" \
    org.opencontainers.image.authors="Lewis Heidrick" \
    org.opencontainers.image.licenses="MIT" \
    org.opencontainers.image.created="${BUILD_DATE}" \
    org.opencontainers.image.revision="${BUILD_REF}" \
    org.opencontainers.image.version="${BUILD_VERSION}"
