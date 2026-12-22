#!/bin/sh
# Duplex: gets the duplex program of the broker's version and runs it. It shows every change and asks before
# making it. One call at the end, so a download that is cut short runs nothing.
main() {
  set -eu
  kept="$HOME/.duplex-chat/computer/duplex"
  dir=$(mktemp -d)
  trap 'rm -rf "$dir"' EXIT
  trap 'exit 130' INT TERM
  if [ '@ACTION@' = disconnect ]; then
    if [ ! -f "$kept" ]; then
      echo 'This computer was not connected to Duplex with its command, so there is nothing to remove.'
      exit 0
    fi
    cp "$kept" "$dir/duplex"
  elif [ "$("$kept" --version 2> /dev/null)" = 'duplex @VERSION@' ]; then
    cp "$kept" "$dir/duplex"
  else
    case "$(uname -s) $(uname -m)" in
      'Linux x86_64') file=duplex-x86_64-unknown-linux-musl.tar.gz ;;
      'Linux aarch64' | 'Linux arm64') file=duplex-aarch64-unknown-linux-musl.tar.gz ;;
      *)
        echo "There is no duplex program for $(uname -s) on $(uname -m). There is one for Linux on x86_64 and arm64, and for Windows on x86_64." >&2
        exit 1
        ;;
    esac
    { get "$dir/SHA256SUMS" '@RELEASE@/SHA256SUMS' && get "$dir/$file" "@RELEASE@/$file"; } || {
      echo 'The duplex program could not be downloaded from @RELEASE@, so nothing was changed.' >&2
      echo 'When Duplex was updated within the last hour, its files may not be there yet: try again later.' >&2
      exit 1
    }
    (cd "$dir" && grep "  $file\$" SHA256SUMS | sha256sum -c - > /dev/null 2>&1) || {
      echo 'The download did not match its checksum, so it was not run.' >&2
      exit 1
    }
    tar -xzf "$dir/$file" -C "$dir" duplex
  fi
  # This script arrives on standard input, so the question is answered on the terminal itself.
  if (: < /dev/tty) 2> /dev/null; then
    "$dir/duplex" @ACTION@ @ARGS@ < /dev/tty
  else
    "$dir/duplex" @ACTION@ @ARGS@ < /dev/null
  fi
}
get() {
  if command -v curl > /dev/null 2>&1; then curl -fsSL -o "$1" "$2"; else wget -qO "$1" "$2"; fi
}
main
