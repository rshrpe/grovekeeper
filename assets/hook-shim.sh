#!/bin/sh
# grovekeeper Git hook shim. Without the grovekeeper binary, only the original hook runs.
if [ -x @BIN@ ]; then
  exec @BIN@ hook-dispatch @STATE@ @HOOK@ "$@"
fi
original=@ORIGINAL@
if [ -f "$original" ] && [ -x "$original" ]; then
  exec "$original" "$@"
fi
exit 0
