#!/usr/bin/env bash
set -euo pipefail

if ! command -v cargo >/dev/null 2>&1; then
  echo "cargo is required" >&2
  exit 1
fi

if ! command -v curl >/dev/null 2>&1; then
  echo "curl is required" >&2
  exit 1
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
work_dir="$(mktemp -d)"
server_log="$work_dir/server.log"
server_pid=""

cleanup() {
  if [[ -n "${server_pid}" ]] && kill -0 "${server_pid}" >/dev/null 2>&1; then
    kill "${server_pid}" >/dev/null 2>&1 || true
    wait "${server_pid}" >/dev/null 2>&1 || true
  fi
  rm -rf "$work_dir"
}

trap cleanup EXIT

pushd "$repo_root" >/dev/null
cargo run -- config/example.conf >"$server_log" 2>&1 &
server_pid=$!
popd >/dev/null

for _ in {1..40}; do
  if curl -fsS http://127.0.0.1:8080/ >/dev/null 2>&1; then
    break
  fi
  sleep 0.25
done

static_status_and_body="$(curl -sS -o "$work_dir/static.html" -w '%{http_code}' http://127.0.0.1:8080/)"
[[ "$static_status_and_body" == "200" ]]
grep -q "localhost" "$work_dir/static.html"

cgi_status_and_body="$(curl -sS -o "$work_dir/cgi.txt" -w '%{http_code}' "http://127.0.0.1:8080/hello.py?name=test")"
[[ "$cgi_status_and_body" == "200" ]]
grep -q "CGI ok" "$work_dir/cgi.txt"
grep -q "QUERY_STRING=name=test" "$work_dir/cgi.txt"

post_status_and_body="$(curl -sS -o "$work_dir/post.txt" -w '%{http_code}' -X POST --data 'hello world' http://127.0.0.1:8080/upload.txt)"
[[ "$post_status_and_body" == "201" ]]
grep -q "Created" "$work_dir/post.txt"

upload_file="$repo_root/public/upload.txt"
grep -q "hello world" "$upload_file"

delete_status_and_body="$(curl -sS -o "$work_dir/delete.txt" -w '%{http_code}' -X DELETE http://127.0.0.1:8080/upload.txt)"
[[ "$delete_status_and_body" == "204" ]]
[[ ! -e "$upload_file" ]]

not_found_status="$(curl -sS -o "$work_dir/not_found.html" -w '%{http_code}' http://127.0.0.1:8080/does-not-exist)"
[[ "$not_found_status" == "404" ]]
grep -q "404 Not Found" "$work_dir/not_found.html"

echo "end-to-end checks passed"