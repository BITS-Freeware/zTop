# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Homebrew formula for zTop.
#
# Until zTop is in a tap, install straight from this repository:
#     brew install --build-from-source packaging/homebrew/ztop.rb
#
# The formula builds the `ztop` binary from the tagged source with Rust
# and registers a `brew services` agent: a read-only ztop agent
# (TLS + pairing, no --allow-control).
#
#     brew services start ztop     # run the agent at login
#     ztop pair                    # a pairing code and the TLS fingerprint
#     brew services stop ztop
#     brew services info ztop      # where the agent's log lives

class Ztop < Formula
  desc "A lightweight system monitor for macOS and Linux"
  homepage "https://github.com/BITS-Freeware/zTop"
  url "https://github.com/BITS-Freeware/zTop.git",
      tag:      "v0.2.0",
      revision: "5c2a614c2262c15648dd7d3eb6a176dfbe9e1719"
  version "0.2.0"
  license any_of: ["MIT", "Apache-2.0"]

  depends_on "rust" => :build

  def install
    # The repository root is a virtual Cargo workspace; the binary lives
    # in crates/ztop.
    system "cargo", "install", "--path", "crates/ztop", "--locked", "--root", prefix
  end

  service do
    # No --pair: the service prints no code into its log. Pair a client
    # with `ztop pair`, run as the same user (decision 0079).
    run [opt_bin/"ztop", "agent", "--tls", "--no-advertise"]
    keep_alive true
    log_path var/"log/ztop-agent.log"
    error_log_path var/"log/ztop-agent.log"
  end
end
