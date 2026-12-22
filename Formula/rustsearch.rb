class Rustsearch < Formula
  desc "Local JSON search engine with a subset of the OpenSearch HTTP API"
  homepage "https://github.com/binadit/RustSearch"
  version "0.2.0-beta.2"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.2/rustsearch-0.2.0-beta.2-macos-aarch64-notarized.tar.gz"
      sha256 "4dd545d4c2dbe1e362455ec4f7e3979cb5ae269dc89eb716f8fa7a4f0e7ec336"
    end
    on_intel do
      url "https://github.com/binadit/RustSearch.git", tag: "v0.2.0-beta.2"
      depends_on "rust" => :build
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.2/rustsearch-0.2.0-beta.2-linux-aarch64.tar.gz"
      sha256 "de5493e1a79e9ffbae52d1890210172b86c5ef7daf6ff3cb99319ada2563ac08"
    end
    on_intel do
      url "https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.2/rustsearch-0.2.0-beta.2-linux-x86_64.tar.gz"
      sha256 "1d07926be774d2e440243d086f58220cc5af56c3abba10e70f349050d27c80fa"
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
