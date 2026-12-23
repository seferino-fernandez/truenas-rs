#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "Usage: $0 <truenas|truenas-mcp> <tag> <checksums-dir>" >&2
  exit 2
fi

bin="$1"
tag="$2"
checksums_dir="$3"
version="${tag#v}"
repo_url="https://github.com/seferino-fernandez/truenas-rs"

case "${bin}" in
  truenas)
    class_name="Truenas"
    desc="TrueNAS from the terminal"
    ;;
  truenas-mcp)
    class_name="TruenasMcp"
    desc="MCP server exposing the TrueNAS API"
    ;;
  *)
    echo "Unsupported binary: ${bin} (expected truenas or truenas-mcp)" >&2
    exit 2
    ;;
esac

read_sha256() {
  local target="$1"
  local file="${checksums_dir}/${bin}-${target}.sha256"
  if [ ! -f "${file}" ]; then
    echo "Missing checksum file: ${file}" >&2
    exit 1
  fi
  local sha
  sha="$(awk 'NR==1 { print $1 }' "${file}")"
  if [[ ! "${sha}" =~ ^[0-9a-f]{64}$ ]]; then
    echo "Invalid SHA-256 checksum in ${file}: ${sha}" >&2
    exit 1
  fi
  printf '%s' "${sha}"
}

sha_macos_arm="$(read_sha256 "aarch64-apple-darwin")"
sha_macos_intel="$(read_sha256 "x86_64-apple-darwin")"
sha_linux_arm="$(read_sha256 "aarch64-unknown-linux-gnu")"
sha_linux_intel="$(read_sha256 "x86_64-unknown-linux-gnu")"

cat <<EOF
class ${class_name} < Formula
  desc "${desc}"
  homepage "${repo_url}"
  version "${version}"
  license "MIT"

  on_macos do
    on_arm do
      url "${repo_url}/releases/download/${tag}/${bin}-aarch64-apple-darwin.tar.gz"
      sha256 "${sha_macos_arm}"
    end
    on_intel do
      url "${repo_url}/releases/download/${tag}/${bin}-x86_64-apple-darwin.tar.gz"
      sha256 "${sha_macos_intel}"
    end
  end

  on_linux do
    on_arm do
      url "${repo_url}/releases/download/${tag}/${bin}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "${sha_linux_arm}"
    end
    on_intel do
      url "${repo_url}/releases/download/${tag}/${bin}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "${sha_linux_intel}"
    end
  end

  def install
    bin.install "${bin}"
    generate_completions_from_executable(bin/"${bin}", "completions")
    man_dir = buildpath/"man"
    system bin/"${bin}", "man", man_dir
    man1.install Dir[man_dir/"*.1"]
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/${bin} --version")
  end
end
EOF
