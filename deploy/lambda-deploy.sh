#!/usr/bin/env bash
set -euo pipefail
# Build single native `bootstrap` binary for AWS Lambda (provided.al2023, arm64).
# Requires: cargo-lambda (https://www.cargo-lambda.info/)
cargo lambda build --release --arm64 --output-format zip
echo "Built Lambda zip at target/lambda/kerna/bootstrap.zip"
