cask "rustsearch-cli" do
  version "0.2.0-beta.3"
  sha256 "090e078173b73573ccad44ece6bb5e59d4010d2dfe963df99d71065a30402f33"

  url "https://github.com/binadit/RustSearch/releases/download/v#{version}/rustsearch-#{version}-macos-aarch64-notarized.tar.gz"
  name "RustSearch CLI"
  desc "Local JSON search server with a subset of the OpenSearch HTTP API"
  homepage "https://github.com/binadit/RustSearch"

  depends_on arch: :arm64

  binary "rustsearch"
end
