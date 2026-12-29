#!/usr/bin/env bash
set -euo pipefail

# The Swift package rewrites the helper's Info.plist and signs it with the
# identity *name*. For ad hoc builds Xcode may provide only the identity "-".
# Use the resolved signing identity (or the configured local one) and surface
# failures before Xcode seals the outer application.
if [[ -n "${EXPANDED_CODE_SIGN_IDENTITY:-}" ]]; then
  export EXPANDED_CODE_SIGN_IDENTITY_NAME="$EXPANDED_CODE_SIGN_IDENTITY"
elif [[ "${CODE_SIGN_IDENTITY:-}" == "-" ]]; then
  export EXPANDED_CODE_SIGN_IDENTITY_NAME=-
fi

resources="$BUILT_PRODUCTS_DIR/LaunchAtLogin_LaunchAtLogin.bundle/Contents/Resources"
/bin/bash -e "$resources/copy-helper-swiftpm.sh"
/usr/bin/codesign --verify --strict "$BUILT_PRODUCTS_DIR/$CONTENTS_FOLDER_PATH/Library/LoginItems/LaunchAtLoginHelper.app"
