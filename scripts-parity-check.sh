#!/usr/bin/env bash
# Lists every place where behaviour depends on the VR runtime. Run it after adding a feature:
# anything new here must be justified in PARITY.md, otherwise the feature must work on both runtimes.
cd "$(dirname "$(readlink -f "$0")")"
grep -rn --include=*.rs -E 'is_open_xr\(\)|is_open_vr\(\)|feature = "openxr"|feature = "openvr"|XrBackend::Open' wayvr/src wlx-common dash-frontend \
  | grep -v -E '^wayvr/src/backend/open(xr|vr)/'
