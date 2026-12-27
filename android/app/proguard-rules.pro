# Rust finds these by name.
-keep class app.stripes.Native { *; }
-keep interface app.stripes.Native$Wake { *; }
-keepclassmembers class * implements app.stripes.Native$Wake {
    void wake();
}

# Readable crash reports.
-keepattributes SourceFile,LineNumberTable
-renamesourcefileattribute SourceFile
