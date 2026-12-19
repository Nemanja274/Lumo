# Rust (JNI) poziva statičke metode LumoActivity po imenu, a native metode se vezuju po imenu
# klase: sve klase aplikacije ostaju kako jesu.
-keep class rs.lumo.tv.** { *; }
-keepclasseswithmembernames class * {
    native <methods>;
}
