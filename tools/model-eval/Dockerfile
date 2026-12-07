# Offline model-eval toolchain: Python 3.12 (what the comma runs), clang for
# tinygrad's CPU backend, ffmpeg to decode the logged HEVC camera streams.
# The sunnypilot checkout and the onnx files are bind-mounted, not baked in.
FROM python:3.12-slim-bookworm

ARG UID=1000
ARG GID=1000

RUN apt-get update && apt-get install -y --no-install-recommends \
        clang ffmpeg git ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

RUN pip install --no-cache-dir \
        "numpy>=2.0" "pycapnp==2.1.0" zstandard setproctitle tqdm requests

RUN groupadd -g ${GID} dev 2>/dev/null || true; \
    useradd -m -u ${UID} -g ${GID} -s /bin/bash dev 2>/dev/null || true
USER ${UID}:${GID}

# /sp = sunnypilot release tree at the device's commit (scripts/fetch-sunnypilot.sh)
ENV PYTHONPATH=/eval:/sp:/sp/tinygrad_repo:/sp/opendbc_repo:/sp/msgq_repo \
    DEV=CPU \
    PYTHONUNBUFFERED=1
WORKDIR /eval
