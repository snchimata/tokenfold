FROM scratch

# The build context contains only the two release binaries and data/.keep.
COPY --chown=65532:65532 tokenfold tokenfold-proxy /usr/local/bin/
COPY --chown=65532:65532 data/ /data/

USER 65532:65532
ENV HOME=/data TMPDIR=/data TOKENFOLD_DATA_DIR=/data
EXPOSE 8787
HEALTHCHECK --interval=30s --timeout=3s --retries=3 CMD ["/usr/local/bin/tokenfold-proxy", "--healthcheck", "--bind", "0.0.0.0:8787"]
ENTRYPOINT ["/usr/local/bin/tokenfold-proxy"]
CMD ["--bind", "0.0.0.0:8787", "--allow-non-loopback-bind"]
