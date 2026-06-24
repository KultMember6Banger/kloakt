# Homebrew formula for Kloakt — installs the prebuilt macOS binary from a
# GitHub release tarball.
#
# NOTE TO MAINTAINER / CI:
#   The `sha256` values below are PLACEHOLDERS and MUST be replaced with the
#   real checksums of the published release assets. On each tagged release the
#   CI should compute `shasum -a 256 kloakt-<arch>-macos.tar.gz` and patch the
#   matching `sha256` line (and bump `version`). Until then `brew install` will
#   fail checksum verification by design.
class Kloakt < Formula
  desc "Cloaked headless browser for AI agents — stealth TLS, smart extraction, SPA fallback"
  homepage "https://github.com/KultMember6Banger/kloakt"
  version "0.1.2"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/KultMember6Banger/kloakt/releases/download/v#{version}/kloakt-aarch64-macos.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000" # PLACEHOLDER aarch64
    end
    on_intel do
      url "https://github.com/KultMember6Banger/kloakt/releases/download/v#{version}/kloakt-x86_64-macos.tar.gz"
      sha256 "1111111111111111111111111111111111111111111111111111111111111111" # PLACEHOLDER x86_64
    end
  end

  def install
    bin.install "kloakt"
  end

  test do
    system "#{bin}/kloakt", "--version"
  end
end
