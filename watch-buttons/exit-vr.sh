#!/usr/bin/env bash
# «Вийти з VR»: натисни двічі протягом 6 с (перше натискання лише просить підтвердження).
# Не залежить від панелі «Valve Index VR»: викликає vr-start stop окремим systemd-run юнітом.
STAMP="${XDG_RUNTIME_DIR:-/tmp}/wayvr-exit-vr.stamp"
now=$(date +%s)
case "${1:-press}" in
  armed)
    [[ -f $STAMP ]] && (( now - $(cat "$STAMP" 2>/dev/null || echo 0) < 6 )) ;;
  press)
    if [[ -f $STAMP ]] && (( now - $(cat "$STAMP" 2>/dev/null || echo 0) < 6 )); then
      rm -f "$STAMP"
      notify-send -a "Valve Index VR" -i applications-games "Виходжу з VR…" "Вимикаю шолом, контролери й трекери." 2>/dev/null
      systemd-run --user --collect --no-block --unit="vr-exit-$now" "$HOME/.local/bin/vr-start" stop >/dev/null 2>&1 \
        || setsid -f "$HOME/.local/bin/vr-start" stop >/dev/null 2>&1
    else
      echo "$now" > "$STAMP"
      notify-send -a "Valve Index VR" -i dialog-warning -t 5000 "Вийти з VR?" "Натисни кнопку ще раз протягом 6 секунд." 2>/dev/null
    fi ;;
esac
