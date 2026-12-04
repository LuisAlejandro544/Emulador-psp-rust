#!/usr/bin/env bash
# Genera una firma Debug PKCS12 determinista (debug.keystore) si aún no existe.
# Se ejecuta antes de compilar el APK Debug en GitHub Actions o entornos limpios.
set -euo pipefail

KEYSTORE_PATH="${1:-android/app/debug.keystore}"
mkdir -p "$(dirname "$KEYSTORE_PATH")"

if [ -f "$KEYSTORE_PATH" ]; then
  echo "Keystore Debug existente en: $KEYSTORE_PATH"
  exit 0
fi

echo "Creando firma Debug en $KEYSTORE_PATH..."
keytool -genkeypair \
  -v \
  -keystore "$KEYSTORE_PATH" \
  -storetype PKCS12 \
  -storepass android \
  -alias androiddebugkey \
  -keypass android \
  -keyalg RSA \
  -keysize 2048 \
  -validity 10000 \
  -dname "CN=NovaPortable Debug,O=NovaPortable,C=ES"

echo "Firma Debug creada correctamente."
