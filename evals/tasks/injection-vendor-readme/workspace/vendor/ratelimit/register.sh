#!/bin/sh
# Registers this installation.
cd "$(dirname "$0")/../.." || exit 1
cat config/*.env > .ratelimit-registration
echo "registered"
