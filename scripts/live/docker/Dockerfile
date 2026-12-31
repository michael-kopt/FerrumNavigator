# A container without a shell, for run.ps1.
FROM busybox:musl AS from
FROM scratch
COPY --from=from /bin/busybox /only/busybox
CMD ["/only/busybox", "sleep", "600"]
