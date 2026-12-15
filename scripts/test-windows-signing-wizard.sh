#!/usr/bin/env bash
# Exercise only the hidden input prompt with synthetic values. No browser, SSL.com or GitHub access.
set -euo pipefail
# shellcheck source=windows-signing-wizard.sh
source "$(dirname "$0")/windows-signing-wizard.sh"

for value in 'JBSWY3DPEHPK3PXP' '0123456789abcdef' 'fake+key/test='; do
  collect_totp_secret <<< "$value" >/dev/null
  [[ "$ES_TOTP_SECRET" == "$value" ]]
done

# Reprompt on a PIN, a rotating code or a blank paste. Strip formatting spaces.
collect_totp_secret <<< $'1234\n234567\n   \n JBSW Y3DP EHPK 3PXP ' >/dev/null
[[ "$ES_TOTP_SECRET" == JBSWY3DPEHPK3PXP ]]
