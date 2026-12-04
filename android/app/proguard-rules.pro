# Reglas ProGuard para preservar clases puente JNI y modelos serializables de Rust.
-keep class com.novaportable.app.nativebridge.RustCoreBridge { *; }
-keep class com.novaportable.app.model.** { *; }
