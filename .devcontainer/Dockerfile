# Dev Container image extending the pinned Linux CI image with Python 3.11+,
# `just`, and the pinned `--strict` verifier tools matching `.github/tool-versions.toml`.
FROM ghcr.io/maximumfreak/peerparty-ci-linux:1.101.0@sha256:f294e656885c61d9a8839d9f837b4ffa30c6575093b15c83e26f2bd238a3091b

ARG DEBIAN_FRONTEND=noninteractive
ARG ACTIONLINT_VERSION=1.7.12
ARG ACTIONLINT_SHA256=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
ARG CARGO_DENY_VERSION=0.22.3
ARG CARGO_MACHETE_VERSION=0.10.1
ARG TYPOS_VERSION=1.53.0
ARG JUST_VERSION=1.60.0
# Ubuntu 22.04 ships Python 3.10; pin the Launchpad deadsnakes/ppa signing key fingerprint
# to install Python 3.11+ (required for stdlib `tomllib`) without legacy trusted.gpg.d.
ARG DEADSNAKES_GPG_FPR=F23C5A6CF475977595C89F51BA6932366A755776

COPY .github/requirements-mypy.txt /tmp/requirements-mypy.txt
COPY .github/requirements-ruff.txt /tmp/requirements-ruff.txt

RUN apt-get update -qq -o Acquire::Retries=3 \
    && apt-get install -y -qq --no-install-recommends -o Acquire::Retries=3 \
      shellcheck \
      ca-certificates \
      curl \
      gnupg \
    && install -d -m 0755 /etc/apt/keyrings \
    && curl -fsSL --retry 4 --retry-all-errors \
      "https://keyserver.ubuntu.com/pks/lookup?op=get&search=0x${DEADSNAKES_GPG_FPR}" \
      -o /tmp/deadsnakes.asc \
    && actual_fpr="$(gpg --batch --show-keys --with-colons /tmp/deadsnakes.asc | awk -F: '/^fpr:/ {print $10; exit}')" \
    && test "${actual_fpr}" = "${DEADSNAKES_GPG_FPR}" \
    && gpg --batch --dearmor -o /etc/apt/keyrings/deadsnakes.gpg /tmp/deadsnakes.asc \
    && chmod 0644 /etc/apt/keyrings/deadsnakes.gpg \
    && rm -f /tmp/deadsnakes.asc \
    && echo "deb [signed-by=/etc/apt/keyrings/deadsnakes.gpg] https://ppa.launchpadcontent.net/deadsnakes/ppa/ubuntu jammy main" \
      > /etc/apt/sources.list.d/deadsnakes.list \
    && apt-get update -qq -o Acquire::Retries=3 \
    && apt-get install -y -qq --no-install-recommends -o Acquire::Retries=3 \
      python3.11 \
      python3.11-venv \
    && rm -rf /var/lib/apt/lists/* /var/cache/apt/* \
    && python3.11 -m venv /opt/peerparty-tools \
    && /opt/peerparty-tools/bin/pip install --no-cache-dir --require-hashes -r /tmp/requirements-mypy.txt \
    && /opt/peerparty-tools/bin/pip install --no-cache-dir --require-hashes -r /tmp/requirements-ruff.txt \
    && rm -f /tmp/requirements-mypy.txt /tmp/requirements-ruff.txt \
    && curl -fsSL --retry 4 --retry-all-errors -o /tmp/actionlint.tar.gz \
      "https://github.com/rhysd/actionlint/releases/download/v${ACTIONLINT_VERSION}/actionlint_${ACTIONLINT_VERSION}_linux_amd64.tar.gz" \
    && printf "%s  /tmp/actionlint.tar.gz\n" "${ACTIONLINT_SHA256}" | sha256sum -c - \
    && tar -xzf /tmp/actionlint.tar.gz -C /usr/local/bin actionlint \
    && rm -f /tmp/actionlint.tar.gz \
    && chmod 755 /usr/local/bin/actionlint \
    && cargo install --locked \
      "cargo-deny@${CARGO_DENY_VERSION}" \
      "cargo-machete@${CARGO_MACHETE_VERSION}" \
      "typos-cli@${TYPOS_VERSION}" \
      "just@${JUST_VERSION}" \
    && rm -rf "${CARGO_HOME}/registry/cache" "${CARGO_HOME}/registry/src"

# Place Python 3.11+ venv first on PATH so `python3`, `mypy`, and `ruff` resolve
# without replacing Ubuntu 22.04's system `/usr/bin/python3`.
ENV PATH=/opt/peerparty-tools/bin:${PATH}
