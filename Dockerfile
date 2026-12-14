# Build from the prepared directory in docs/container.md.
FROM scratch
LABEL org.opencontainers.image.title="RustSearch" \
      org.opencontainers.image.source="https://github.com/binadit/RustSearch" \
      org.opencontainers.image.licenses="Apache-2.0"
COPY rustsearch /rustsearch
COPY LICENSE THIRD-PARTY-NOTICES.txt /licenses/
COPY --chown=65532:65532 state/ /var/lib/rustsearch/
USER 65532:65532
STOPSIGNAL SIGINT
ENTRYPOINT ["/rustsearch"]
CMD ["--data", "/var/lib/rustsearch/data", "--bind", "127.0.0.1:9200"]
