# SPDX-License-Identifier: GPL-3.0-or-later
#
# The image of Netdata from a signed release: see README.md. The context is the root of the repository, and there are two or
# three more:
#   programs    the directory with nd-manager, from packaging/manager/make-programs.sh
#   release     the release, as an OCI layout
#   dem-inputs  only for the target 'dem': the browser runtime, as for packaging/docker/Dockerfile

ARG BASE=netdata/base:v3

# ----------------------------------------------------------------------------------------------------------------------
# nd-manager checks the signature of the release and the digests of its files, and installs it into a store. The image gets
# the directory of the release alone.
FROM ${BASE} AS installer
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# hadolint ignore=DL3022
COPY --from=programs --chown=0:0 --chmod=0755 nd-manager /usr/sbin/nd-manager
RUN mkdir -p /etc/netdata-manager /image/opt

FROM installer AS regular-release
COPY --chown=0:0 --chmod=0644 packaging/manager/docker/regular.yaml /etc/netdata-manager/config.yaml
RUN --mount=type=bind,from=release,source=.,target=/release \
    nd-manager update --from /release && \
    mv "$(readlink -e /var/lib/netdata-manager/store/current)" /image/opt/netdata-release

FROM installer AS dem-release
COPY --chown=0:0 --chmod=0644 packaging/manager/docker/dem.yaml /etc/netdata-manager/config.yaml
RUN --mount=type=bind,from=release,source=.,target=/release \
    nd-manager update --from /release && \
    mv "$(readlink -e /var/lib/netdata-manager/store/current)" /image/opt/netdata-release

# ----------------------------------------------------------------------------------------------------------------------
# All but the release
FROM ${BASE} AS common
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]

ARG BUILD_DATE
ARG BUILD_VERSION
LABEL org.opencontainers.image.authors="Netdatabot <bot@netdata.cloud>"
LABEL org.opencontainers.image.url="https://netdata.cloud"
LABEL org.opencontainers.image.documentation="https://learn.netdata.cloud"
LABEL org.opencontainers.image.source="https://github.com/netdata/netdata"
LABEL org.opencontainers.image.title="Netdata Agent"
LABEL org.opencontainers.image.description="Official Netdata Agent Docker Image"
LABEL org.opencontainers.image.vendor="Netdata Inc."
LABEL org.opencontainers.image.created=${BUILD_DATE}
LABEL org.opencontainers.image.version=${BUILD_VERSION}

ENV DOCKER_GRP=netdata
ENV DOCKER_USR=netdata
ENV NETDATA_LISTENER_PORT=19999
EXPOSE $NETDATA_LISTENER_PORT
ENV NETDATA_EXTRA_DEB_PACKAGES=""

COPY --chown=0:0 --chmod=0755 packaging/manager/docker/run.sh packaging/manager/docker/health.sh /usr/sbin/
COPY --chown=0:0 --chmod=0755 packaging/manager/docker/netdata.sh /usr/sbin/netdata
COPY --chown=0:0 --chmod=0755 system/edit-config /etc/netdata/
# hadolint ignore=DL3022
COPY --from=programs --chown=0:0 --chmod=0755 nd-manager /usr/sbin/nd-manager

ARG NETDATA_UID=201
ARG NETDATA_GID=201
# The group of the directories is that of root, because some platforms start containers as a random user in this group.
RUN addgroup --gid "${NETDATA_GID}" --system "${DOCKER_GRP}" && \
    adduser --system --no-create-home --shell /usr/sbin/nologin --uid "${NETDATA_UID}" --home /etc/netdata \
      --group "${DOCKER_USR}" && \
    install -d -o "${NETDATA_UID}" -g 0 -m 0770 /var/lib/netdata /var/lib/netdata/registry /var/lib/netdata/cloud.d \
      /var/cache/netdata && \
    install -d -o "${NETDATA_UID}" -g 0 -m 0775 /var/log/netdata /run/netdata && \
    for name in access aclk collector health; do ln -s /dev/stdout "/var/log/netdata/${name}.log"; done && \
    for name in error daemon; do ln -s /dev/stderr "/var/log/netdata/${name}.log"; done && \
    for path in usr/lib/netdata usr/libexec/netdata usr/share/netdata usr/sbin/log2journal usr/sbin/nd-mcp usr/sbin/nd-run \
      usr/sbin/netdata-claim.sh usr/sbin/netdata-support-bundle usr/sbin/netdatacli usr/sbin/systemd-cat-native; do \
      mkdir -p "/${path%/*}" && ln -s "/opt/netdata-release/${path}" "/${path}"; \
    done && \
    printf "INSTALL_TYPE='oci'\nPREBUILT_ARCH='%s'\n" "$(dpkg --print-architecture | sed s/armhf/armv7l/)" > /etc/netdata/.install-type && \
    ln -s /usr/lib/netdata/conf.d /etc/netdata/orig && \
    mkdir -p /etc/netdata/{charts.d,custom-plugins.d,go.d,health.d,otel.d,python.d,ssl,statsd.d} && \
    cp -a /etc/netdata /etc/netdata.stock && \
    mkdir /etc/netdata-manager && touch /etc/netdata-manager/image

ENTRYPOINT ["/usr/sbin/run.sh"]

HEALTHCHECK --interval=60s --timeout=10s --retries=3 CMD ["/usr/sbin/health.sh"]

# As in other images, for those that are built from this one
SHELL ["/bin/sh", "-c"]

# ----------------------------------------------------------------------------------------------------------------------
# The variant with 'dem', but without a browser runtime: for tests
FROM common AS dem-without-runtime
COPY --from=dem-release /image/ /

FROM dem-without-runtime AS dem-runtime
# It is sealed for this path. The user of the Agent has to own it, and nobody else may read it.
RUN --mount=type=bind,from=dem-inputs,source=.,target=/dem-inputs \
    install -d -m 0700 -o netdata -g netdata /opt/netdata-dem-runtime && \
    mkdir /tmp/preload && \
    printf 'runtime:\n  mode: managed\n  offline_keyring: /dem-inputs/release-public.gpg\n' > /tmp/preload/dem.conf && \
    runuser -u netdata -- /usr/libexec/netdata/plugins.d/dem.plugin runtime preload \
      --config-dir /tmp/preload --root /opt/netdata-dem-runtime \
      --release /dem-inputs/release.json --archive /dem-inputs/runtime.tar.zst

FROM dem-without-runtime AS dem
COPY --from=dem-runtime --chown=netdata:netdata /opt/netdata-dem-runtime /opt/netdata-dem-runtime
# The plugin of a release does not know this path by itself. Not in /etc/netdata, whose files would stay in volumes for good.
RUN chmod 0700 /opt/netdata-dem-runtime && \
    conf=/opt/netdata-release/usr/lib/netdata/conf.d/dem.conf && \
    sed -i -e 's,^  # mode: preloaded$,  mode: preloaded,' \
      -e 's,^  # preload_path: /opt/netdata-dem-runtime$,  preload_path: /opt/netdata-dem-runtime,' "${conf}" && \
    grep -qx '  mode: preloaded' "${conf}" && \
    grep -qx '  preload_path: /opt/netdata-dem-runtime' "${conf}" && \
    runuser -u netdata -- /usr/libexec/netdata/plugins.d/dem.plugin runtime preload-validate

# Without --target, this one is built.
FROM common AS regular
COPY --from=regular-release /image/ /
