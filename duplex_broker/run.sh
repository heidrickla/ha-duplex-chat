#!/usr/bin/with-contenv sh
# Options reach the broker through the environment, not argv, so secrets stay out of the
# process list. /data persists across add-on updates.
# with-contenv: s6-overlay keeps the container environment, SUPERVISOR_TOKEN included, out of CMD otherwise.
set -eu

OPTS=/data/options.json
opt() { jq -r ".$1 // empty" "$OPTS"; }

DUPLEX_DATA_DIR=/data
DUPLEX_HOST=0.0.0.0
DUPLEX_PORT=8790
DUPLEX_USER_AUTH=ingress
DUPLEX_PAIRING_CODE="$(opt pairing_code)"
DUPLEX_ENROLLMENT_TOKEN="$(opt enrollment_token)"
DUPLEX_SERVICES="$(jq -c '.services // []' "$OPTS")"
DUPLEX_OWNER_NAME="$(opt owner_name)"
DUPLEX_WAKER_TOKEN="$(opt waker_token)"
DUPLEX_SPAWN_REQUIRES_OWNER="$(opt spawn_requires_owner)"
DUPLEX_DEVICE_TOKEN_GRACE="$(opt device_token_grace)"
DUPLEX_LOG_LEVEL="$(opt log_level)"
DUPLEX_MODEL_URL="$(opt model_url)"
DUPLEX_MODEL_NAME="$(opt model_name)"
DUPLEX_MODEL_TIMEOUT="$(opt model_timeout)"
DUPLEX_MODEL_ACTIONS="$(opt model_actions)"
DUPLEX_MODEL_TOOLS_NAME="$(opt model_tools_name)"
DUPLEX_MODEL_NO_THINKING="$(opt model_no_thinking)"
DUPLEX_MODEL_MEMBER_TITLE="$(opt model_member_title)"
DUPLEX_CONNECTOR_TITLE="$(opt connector_member_title)"
DUPLEX_CONFIG_DIR=/config
DUPLEX_WAKE_TIMEOUT="$(opt wake_timeout)"
DUPLEX_REWAKE_INTERVAL="$(opt rewake_interval)"
DUPLEX_REWAKE_LIMIT="$(opt rewake_limit)"
DUPLEX_HOLD_AFTER="$(opt hold_after)"
DUPLEX_BINDING_IDLE_HOURS="$(opt binding_idle_hours)"
DUPLEX_DELIVERY_GONE_HOURS="$(opt delivery_gone_hours)"
DUPLEX_CONNECTOR_URL="$(opt connector_url)"
DUPLEX_CONNECTOR_PORT=8791
DUPLEX_CONNECTOR_ORIGINS="$(jq -c '.connector_allowed_origins // []' "$OPTS")"
DUPLEX_BREACH_ORCHESTRATORS="$(jq -c '.breach_orchestrators // {}' "$OPTS")"
DUPLEX_BREACH_REPOSITORY="$(opt breach_repository)"
export DUPLEX_CONNECTOR_URL DUPLEX_CONNECTOR_PORT DUPLEX_CONNECTOR_ORIGINS DUPLEX_BREACH_ORCHESTRATORS DUPLEX_BREACH_REPOSITORY
export DUPLEX_WAKE_TIMEOUT DUPLEX_REWAKE_INTERVAL DUPLEX_REWAKE_LIMIT DUPLEX_HOLD_AFTER DUPLEX_BINDING_IDLE_HOURS DUPLEX_DELIVERY_GONE_HOURS
export DUPLEX_MODEL_URL DUPLEX_MODEL_NAME DUPLEX_MODEL_TIMEOUT DUPLEX_MODEL_ACTIONS DUPLEX_MODEL_TOOLS_NAME
export DUPLEX_MODEL_NO_THINKING DUPLEX_SPAWN_REQUIRES_OWNER
export DUPLEX_MODEL_MEMBER_TITLE DUPLEX_CONNECTOR_TITLE DUPLEX_CONFIG_DIR DUPLEX_SERVICES DUPLEX_OWNER_NAME
export DUPLEX_DATA_DIR DUPLEX_HOST DUPLEX_PORT DUPLEX_USER_AUTH DUPLEX_PAIRING_CODE \
  DUPLEX_ENROLLMENT_TOKEN DUPLEX_WAKER_TOKEN DUPLEX_DEVICE_TOKEN_GRACE DUPLEX_LOG_LEVEL

pairing="unset"; [ -n "$DUPLEX_PAIRING_CODE" ] && pairing="set"
enrollment="unset"; [ -n "$DUPLEX_ENROLLMENT_TOKEN" ] && enrollment="set"
echo "[duplex-broker] starting, log_level=${DUPLEX_LOG_LEVEL:-info}, pairing code $pairing, enrollment token $enrollment"
exec /opt/venv/bin/python -m duplex_broker
