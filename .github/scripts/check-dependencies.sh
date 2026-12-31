#!/usr/bin/env bash
set -euo pipefail
ui_media='gtk[0-9]*|gdk[0-9]*|egui|eframe|winit|wgpu|tauri|iced|image|png|fast_image_resize|zune-core|ammonia|html5ever|gif|jpeg-decoder|zune-jpeg|webp|libwebp-sys|ravif|jpeg|avif|tiff|exr|qoi|giflib|libpng|mozjpeg|vulkano|ash|skia|slint|fltk|qt[0-9]*'
runtime='tokio|async-std|rusqlite|libsqlite3-sys|sqlx|reqwest|hyper|axum|tungstenite|ureq|rustls|socket2'
for crate in sc-model sc-protocol sc-storage sc-ipc sc-core sc-client scd sc-server sc-worker sc-ui-core sc-ffi-ui sc-ffi-android; do
  forbidden="$ui_media"
  if [[ $crate == sc-worker ]]; then forbidden="$runtime|sc-client|sc-server|sc-core|gtk[0-9]*|gdk[0-9]*|egui|winit|wgpu|image|iced|tauri"; fi
  if [[ $crate == sc-model ]]; then forbidden+="|$runtime"; fi
  if [[ $crate == sc-ipc ]]; then forbidden+="|tokio"; fi
  if [[ $crate == sc-core ]]; then forbidden+="|tokio|hyper|axum|rustls|sc-client"; fi
  if [[ $crate == sc-server ]]; then forbidden+="|sc-core|sc-client|sc-ipc|sc-ui-core|sc-ffi|jni|zbus"; fi
  if [[ $crate == scd || $crate == sc-client ]]; then forbidden+="|sc-server|axum|reqwest|sc-ffi|jni|libdbus-sys"; fi
  if [[ $crate == sc-ffi-android ]]; then forbidden+="|sc-server|axum|scd|sc-worker|sc-ffi-ui|zbus"; fi
  if [[ $crate == sc-ui-core || $crate == sc-ffi-ui ]]; then
    forbidden+="|jni|sc-ffi-android|sc-core|sc-client|sc-server|sc-storage|sc-worker|scd|rusqlite|libsqlite3-sys|sqlx|reqwest|hyper|axum|tungstenite|tokio-tungstenite|ureq|rustls"
  fi
  forbidden+="|openssl|native-tls|openmls|sqlcipher"
  cargo tree --locked -p "$crate" --edges normal --target all --prefix none |
    awk -v re="^($forbidden)(-|$)" '$1 ~ re {print "Forbidden dependency:", $0; bad=1} END {exit bad}'
done

# Include dev/build edges too for the exported UI library.
cargo tree --locked -p sc-ffi-ui --prefix none |
  awk '$1 ~ /^(rusqlite|hyper|tokio-tungstenite|png|zune-jpeg|fast_image_resize)(-|$)/ {print "Forbidden dependency:", $0; bad=1} END {exit bad}'

bash .github/scripts/check-android.sh
