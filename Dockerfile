FROM rust:1.88-trixie AS builder

WORKDIR /app
COPY . .
ARG CARGO_BUILD_JOBS=1
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
ENV CARGO_INCREMENTAL=0
# hashtrinity/telos-client are private Ptyktos git deps fetched over https; rewrite to ssh
# and forward the host's running ssh-agent (docker build --ssh default) so cargo can auth.
RUN git config --global url."ssh://git@github.com/".insteadOf "https://github.com/" \
    && git config --global url."ssh://git@gitlab.tas.twn.network/".insteadOf "https://gitlab.tas.twn.network/" \
    && mkdir -p -m 0700 ~/.ssh \
    && ssh-keyscan github.com >> ~/.ssh/known_hosts 2>/dev/null \
    && ssh-keyscan gitlab.tas.twn.network >> ~/.ssh/known_hosts 2>/dev/null
# memoryfold (a transitive dep via telos-client) declares `kleis = { path =
# "/home/ctown/projects/kleis" }` as an absolute host path in its own Cargo.toml --
# exposed here as the named build context "kleis" (see docker build --build-context)
# so it resolves at that same absolute path inside the container, matching the host.
# The source commit is stamped into the binary by build.rs. A build context has no .git, so pass it:
#   docker build --build-arg HUB_GIT_SHA=$(git rev-parse HEAD) --build-arg HUB_GIT_DIRTY=0 ...   (1 if the tree is dirty)
ARG HUB_GIT_SHA=
ARG HUB_GIT_DIRTY=
RUN --mount=type=ssh --mount=type=bind,from=kleis,target=/home/ctown/projects/kleis cargo build --release --bin hub

FROM gcr.io/distroless/cc-debian13:debug-nonroot AS runtime
WORKDIR /app
COPY --from=builder /app/target/release/hub /usr/local/bin/hub

ENV PORT 3000
EXPOSE 3000

ENTRYPOINT ["/usr/local/bin/hub"]
