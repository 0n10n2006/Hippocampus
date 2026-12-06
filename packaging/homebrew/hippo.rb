# Homebrew formula template. For each release, copy into a tap repository
# (e.g. homebrew-tap/Formula/hippo.rb) and fill in VERSION and the four
# SHA-256 values from the release's .sha256 files.
class Hippo < Formula
  desc "Shared, poison-resistant project memory for coding agents"
  homepage "https://github.com/0n10n2006/Hippocampus"
  version "VERSION"

  on_macos do
    on_arm do
      url "https://github.com/0n10n2006/Hippocampus/releases/download/v#{version}/hippo-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "SHA256_AARCH64_APPLE_DARWIN"
    end
    on_intel do
      url "https://github.com/0n10n2006/Hippocampus/releases/download/v#{version}/hippo-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "SHA256_X86_64_APPLE_DARWIN"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/0n10n2006/Hippocampus/releases/download/v#{version}/hippo-v#{version}-aarch64-unknown-linux-musl.tar.gz"
      sha256 "SHA256_AARCH64_UNKNOWN_LINUX_MUSL"
    end
    on_intel do
      url "https://github.com/0n10n2006/Hippocampus/releases/download/v#{version}/hippo-v#{version}-x86_64-unknown-linux-musl.tar.gz"
      sha256 "SHA256_X86_64_UNKNOWN_LINUX_MUSL"
    end
  end

  def install
    bin.install "hippo"
  end

  test do
    system "#{bin}/hippo", "--version"
  end
end
