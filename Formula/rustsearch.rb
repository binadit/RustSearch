class Rustsearch < Formula
  desc "Local JSON search engine with a subset of the OpenSearch HTTP API"
  homepage "https://github.com/binadit/RustSearch"
  version "0.2.0-beta.1"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.1/rustsearch-0.2.0-beta.1-macos-aarch64-notarized.tar.gz"
      sha256 "f9e58a45d6c9149f46b476625a2d77da40af93b25c5f7fa2dc19b40d2f90b0e2"
    end
    on_intel do
      url "https://github.com/binadit/RustSearch.git", tag: "v0.2.0-beta.1"
      depends_on "rust" => :build
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.1/rustsearch-0.2.0-beta.1-linux-aarch64.tar.gz"
      sha256 "f49c089e7dcb62497e2ba9a421e27983f48f97224603807c2d899252889db18f"
    end
    on_intel do
      url "https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.1/rustsearch-0.2.0-beta.1-linux-x86_64.tar.gz"
      sha256 "c61a5ef3b2bbfc9ecf4ff8b11efb51e3c8addd0e7b91d27af2e491c696a78b92"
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
