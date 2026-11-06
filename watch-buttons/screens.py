#!/usr/bin/env python3
"""Маленьке вікно: обрати інший монітор для екрана у WayVR.
Натискаєш «Обрати знову» біля екрана — з'являється системний вибір монітора,
вибір запам'ятовується (і після перезапуску WayVR/комп'ютера питати не буде)."""
import os, re, subprocess, sys, fcntl

lock = open(os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/tmp"), "wayvr-screens-picker.lock"), "w")
try:
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
except OSError:
    sys.exit(0)  # вікно вже відкрите

from PySide6.QtWidgets import QApplication, QWidget, QVBoxLayout, QHBoxLayout, QLabel, QPushButton
from PySide6.QtCore import Qt

CTL = os.path.expanduser("~/.local/bin/wayvrctl")

def outputs():
    out = subprocess.run(["kscreen-doctor", "-o"], capture_output=True, text=True).stdout
    out = re.sub(r"\x1b\[[0-9;]*m", "", out)
    names = []
    for m in re.finditer(r"^Output:\s+\d+\s+(\S+)", out, re.M):
        if not m.group(1).startswith("Virtual"):
            names.append(m.group(1))
    return names

app = QApplication(sys.argv)
w = QWidget()
w.setWindowTitle("Екрани у VR")
w.setWindowFlag(Qt.WindowStaysOnTopHint, True)
lay = QVBoxLayout(w)
status = QLabel("Обери екран, який треба змінити:")
status.setStyleSheet("font-size:18px")
lay.addWidget(status)

def repick(name):
    r = subprocess.run([CTL, "screen-repick", name], capture_output=True, text=True)
    if r.returncode == 0:
        status.setText(f"{name}: зараз з'явиться вибір монітора — обери його.")
    else:
        status.setText("WayVR не відповідає. Він запущений?")

for n in outputs() or ["(моніторів не знайдено)"]:
    row = QHBoxLayout()
    lab = QLabel(n); lab.setStyleSheet("font-size:20px")
    b = QPushButton("Обрати знову"); b.setStyleSheet("font-size:20px;padding:12px 18px")
    b.clicked.connect(lambda _=False, n=n: repick(n))
    row.addWidget(lab, 1); row.addWidget(b)
    lay.addLayout(row)
close = QPushButton("Закрити"); close.setStyleSheet("font-size:18px;padding:8px")
close.clicked.connect(w.close)
lay.addWidget(close)
w.resize(520, 80)
w.show()
sys.exit(app.exec())
