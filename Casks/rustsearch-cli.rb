cask "rustsearch-cli" do
  version "0.2.0-beta.1"
  sha256 "f9e58a45d6c9149f46b476625a2d77da40af93b25c5f7fa2dc19b40d2f90b0e2"

  url "https://github.com/binadit/RustSearch/releases/download/v#{version}/rustsearch-#{version}-macos-aarch64-notarized.tar.gz"
  name "RustSearch CLI"
  desc "Local JSON search server with a subset of the OpenSearch HTTP API"
  homepage "https://github.com/binadit/RustSearch"

  depends_on arch: :arm64

  binary "rustsearch"
end
