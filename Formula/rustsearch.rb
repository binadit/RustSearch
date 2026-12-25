class Rustsearch < Formula
  desc "Local JSON search engine with a subset of the OpenSearch HTTP API"
  homepage "https://github.com/binadit/RustSearch"
  version "0.2.0-beta.3"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.3/rustsearch-0.2.0-beta.3-macos-aarch64-notarized.tar.gz"
      sha256 "090e078173b73573ccad44ece6bb5e59d4010d2dfe963df99d71065a30402f33"
    end
    on_intel do
      url "https://github.com/binadit/RustSearch.git", tag: "v0.2.0-beta.3"
      depends_on "rust" => :build
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.3/rustsearch-0.2.0-beta.3-linux-aarch64.tar.gz"
      sha256 "c22f26ed1879c352769d09cae0ed27a722d94d787a67beacdb730508f2a5d281"
    end
    on_intel do
      url "https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.3/rustsearch-0.2.0-beta.3-linux-x86_64.tar.gz"
      sha256 "6857215ab992880b86edd7bbacc2419188561af60f0e74bef480c9116e02a479"
    end
  end

  def install
    if OS.mac? && Hardware::CPU.intel?
      system "cargo", "install", "--locked", "--path", "server", "--root", prefix
    else
      bin.install "rustsearch"
      doc.install "THIRD-PARTY-NOTICES.txt"
    end
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/rustsearch --version")
  end
end
