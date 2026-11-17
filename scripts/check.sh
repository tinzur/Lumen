#!/bin/sh
# Everything the repo checks, in one command. The hook runs this same work.
set -eu

sh .githooks/pre-commit
