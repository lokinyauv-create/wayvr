#!/usr/bin/env bash
# «Вийти з VR»: 3 натискання поспіль, між ними не більше 4 с (інакше відлік скидається).
# Не залежить від панелі «Valve Index VR»: викликає vr-start stop окремим systemd-run юнітом.
STAMP="${XDG_RUNTIME_DIR:-/tmp}/wayvr-exit-vr.stamp"   # "кліки час"
NEED=3 WINDOW=4
now=$(date +%s)
[[ -f $STAMP ]] && read -r count at < "$STAMP"
count=${count:-0}; at=${at:-0}
(( now - at >= WINDOW )) && count=0
say() { notify-send -a "Valve Index VR" -i "$1" -t 4000 -h string:x-canonical-private-synchronous:vr-exit "$2" "$3" 2>/dev/null; }
case "${1:-press}" in
  armed) (( count > 0 && now - at < WINDOW )) ;;
  press)
    count=$((count + 1))
    if (( count >= NEED )); then
      rm -f "$STAMP"
      say applications-games "Виходжу з VR…" "Вимикаю шолом, контролери й трекери."
      systemd-run --user --collect --no-block --unit="vr-exit-$now" "$HOME/.local/bin/vr-start" stop >/dev/null 2>&1 \
        || setsid -f "$HOME/.local/bin/vr-start" stop >/dev/null 2>&1
    else
      echo "$count $now" > "$STAMP"
      left=$((NEED - count))
      say dialog-warning "Вихід: ще $left $([[ $left == 1 ]] && echo клік || echo кліки)" "Натискай далі протягом 4 секунд, інакше відлік скинеться."
    fi ;;
esac
