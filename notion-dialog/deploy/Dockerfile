# The server binary is built outside this image, by the notion-dialog
# workflow, in the Debian release the image runs:
#
#   docker run --rm -v "$PWD:/src" -w /src/notion-dialog rust:1.93.0-bookworm \
#     cargo build --locked --release -p notion-dialog
FROM debian:bookworm-slim
WORKDIR /app
COPY target/release/notion-dialog /usr/local/bin/notion-dialog
COPY web ./web
COPY board/web ./board/web
COPY deploy/entrypoint.sh /entrypoint.sh
EXPOSE 8080
ENTRYPOINT ["sh", "/entrypoint.sh"]
