#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

INSTALL_PREFIX=${INSTALL_PREFIX:-""}
INSTALL=${INSTALL:-"install"}
INSTALL_OWNER=${INSTALL_OWNER:-"-o root -g root"}
DESTDIR=${DESTDIR:-"/usr/local"}

if [ "${DESTDIR}" = "/" ]; then
  BINDIR="/usr/bin"
  SHAREDIR="/usr/share"
else
  BINDIR="${DESTDIR}/bin"
  SHAREDIR="${DESTDIR}/share"
fi
APPDIR="${SHAREDIR}/applications"
ICONDIR="${SHAREDIR}/icons/hicolor"

for bin in ghvisualize ghvisualize-agent; do
  if [ ! -f "target/release/${bin}" ]; then
    echo "target/release/${bin} not found, run 'cargo build --release' first" >&2
    exit 1
  fi
done

echo "Installing binaries"
"${INSTALL}" -d -m 755 ${INSTALL_OWNER} "${INSTALL_PREFIX}${BINDIR}" || exit 1
for bin in ghvisualize ghvisualize-agent; do
  "${INSTALL}" -m 755 ${INSTALL_OWNER} "target/release/${bin}" "${INSTALL_PREFIX}${BINDIR}" || exit 1
done

echo "Installing desktop file"
"${INSTALL}" -d -m 755 ${INSTALL_OWNER} "${INSTALL_PREFIX}${APPDIR}" || exit 1
"${INSTALL}" -m 644 ${INSTALL_OWNER} ghvisualize.desktop "${INSTALL_PREFIX}${APPDIR}" || exit 1

echo "Installing icons"
"${INSTALL}" -d -m 755 ${INSTALL_OWNER} "${INSTALL_PREFIX}${ICONDIR}/scalable/apps" || exit 1
"${INSTALL}" -m 644 ${INSTALL_OWNER} assets/logo.svg "${INSTALL_PREFIX}${ICONDIR}/scalable/apps/ghvisualize.svg" || exit 1
for size in 32 64 256; do
  "${INSTALL}" -d -m 755 ${INSTALL_OWNER} "${INSTALL_PREFIX}${ICONDIR}/${size}x${size}/apps" || exit 1
  "${INSTALL}" -m 644 ${INSTALL_OWNER} "assets/logo-${size}.png" "${INSTALL_PREFIX}${ICONDIR}/${size}x${size}/apps/ghvisualize.png" || exit 1
done

# Refresh desktop caches when installing into the live system (not when staging).
if [ -z "${INSTALL_PREFIX}" ]; then
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q "${APPDIR}" || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t "${ICONDIR}" || true
  fi
fi

echo "Installation successful"
