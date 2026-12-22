cask "rustsearch-cli" do
  version "0.2.0-beta.2"
  sha256 "4dd545d4c2dbe1e362455ec4f7e3979cb5ae269dc89eb716f8fa7a4f0e7ec336"

  url "https://github.com/binadit/RustSearch/releases/download/v#{version}/rustsearch-#{version}-macos-aarch64-notarized.tar.gz"
  name "RustSearch CLI"
  desc "Local JSON search server with a subset of the OpenSearch HTTP API"
  homepage "https://github.com/binadit/RustSearch"

  depends_on arch: :arm64

  binary "rustsearch"
end
