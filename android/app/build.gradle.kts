import java.io.File
import java.net.URI
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.util.Properties
import java.util.zip.ZipInputStream

plugins {
    alias(libs.plugins.android.application)
}

// Podrazumevano pravi i 64-bitni (arm64-v8a) i 32-bitni (armeabi-v7a) APK + univerzalni.
// Za samo jedan ABI: ./gradlew assembleRelease -Pabis=arm64-v8a
val abis: List<String> = (project.findProperty("abis") as String? ?: "arm64-v8a,armeabi-v7a")
    .split(',').map { it.trim() }.filter { it.isNotEmpty() }

fun parseVer(v: String): List<Int> =
    v.split('.', '-', '_').map { it.toIntOrNull() ?: 0 }

fun compareVer(a: String, b: String): Int {
    val va = parseVer(a)
    val vb = parseVer(b)
    for (i in 0 until maxOf(va.size, vb.size)) {
        val cmp = va.getOrElse(i) { 0 }.compareTo(vb.getOrElse(i) { 0 })
        if (cmp != 0) return cmp
    }
    return 0
}

fun findSdkDir(): File? {
    val localProps = rootProject.file("local.properties")
    if (localProps.isFile) {
        val props = Properties()
        localProps.inputStream().use { props.load(it) }
        props.getProperty("sdk.dir")?.takeIf { it.isNotBlank() }?.let {
            val f = File(it)
            if (f.isDirectory) return f
        }
    }
    for (env in listOf("ANDROID_HOME", "ANDROID_SDK_ROOT")) {
        System.getenv(env)?.takeIf { it.isNotBlank() }?.let {
            val f = File(it)
            if (f.isDirectory) return f
        }
    }
    System.getenv("LOCALAPPDATA")?.takeIf { it.isNotBlank() }?.let {
        val f = File(it, "Android/Sdk")
        if (f.isDirectory) return f
    }
    System.getProperty("user.home")?.takeIf { it.isNotBlank() }?.let { home ->
        for (sub in listOf("Android/Sdk", "Android/sdk")) {
            val f = File(home, sub)
            if (f.isDirectory) return f
        }
    }
    return null
}

fun findNewestNdk(sdk: File?): File? =
    sdk?.let { File(it, "ndk") }
        ?.listFiles()
        ?.filter { it.isDirectory && (File(it, "source.properties").isFile || File(it, "toolchains").isDirectory) }
        ?.maxWithOrNull { a, b -> compareVer(a.name, b.name) }

val detectedNdkDir: File? = findNewestNdk(findSdkDir())

android {
    namespace = "rs.lumo.tv"
    // dev.jdtech.mpv:libmpv:1.1.0 zahteva minCompileSdk = 37
    compileSdk = 37
    detectedNdkDir?.let { ndkVersion = it.name }

    defaultConfig {
        applicationId = "rs.lumo.tv"
        // AImageReader (MediaCodec bez kopiranja) i libmpv paket traže Android 8+
        minSdk = 26
        // 34: bez obaveznog crtanja ispod sistemskih traka (Android 15) i novog "nazad" (16)
        targetSdk = 34
        // veće od stare (Kotlin) verzije: instalira se preko nje, podaci ostaju
        versionCode = 204
        versionName = "2.0.4"
    }

    // poseban APK po procesoru (manji) + univerzalni (oba);
    // 32-bitni uređaji / projektori -> app-armeabi-v7a-release.apk
    splits {
        abi {
            isEnable = true
            reset()
            include(*abis.toTypedArray())
            isUniversalApk = abis.size > 1
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            // kao ranije: potpis debug ključem ovog računara (instalacija preko stare verzije)
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    packaging {
        jniLibs {
            // nekompresovane .so u APK-u: učitavaju se direktno (i libmpv/FFmpeg po imenu),
            // bez kopije na (mali) disk uređaja
            useLegacyPackaging = false
            // izbaci neizabrane ABI-je (npr. x86/x86_64 iz libmpv AAR-a da ne naduvaju univerzalni APK)
            for (candidate in listOf("arm64-v8a", "armeabi-v7a", "x86", "x86_64")) {
                if (candidate !in abis) {
                    excludes += "lib/$candidate/*.so"
                }
            }
        }
        resources {
            excludes += setOf(
                "/META-INF/{AL2.0,LGPL2.1}",
                "DebugProbesKt.bin",
                "kotlin-tooling-metadata.json"
            )
        }
    }

    lint {
        checkReleaseBuilds = false
        abortOnError = false
    }

    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
    }
}

dependencies {
    // libmpv.so + FFmpeg (.so) za arm64-v8a i armeabi-v7a
    implementation(libs.libmpv)
}

// --- Rust biblioteka (interfejs + plejer) -------------------------------------------------------
// Pre svakog builda: cargo ndk pravi liblumo_app.so za tražene ABI-je u src/main/jniLibs.
// Za 32-bitni armeabi-v7a ne postoje gotovi Skia binarni paketi na GitHub-u: prvi build automatski
// preuzima Skia izvor (i prenosivi Python 3 / Ninja ako fale na Windows-u), kompajlira Skia i
// pakuje je u android/skia-binaries/, pa svaki sledeći build traje ~1 sekundu.
// Preskakanje Rust koraka (već napravljeno): ./gradlew assembleRelease -PskipRust

val rustRoot: File = rootProject.projectDir.parentFile
val jniLibsDir: File = file("src/main/jniLibs")
val skiaBinariesDir: File = rootProject.file("skia-binaries")
val skiaToolsDir: File = rootProject.file(".gradle/skia-tools")
val skipRust: Boolean = project.hasProperty("skipRust")
val isWindows: Boolean = System.getProperty("os.name").lowercase().contains("win")
val sdkDir = androidComponents.sdkComponents.sdkDirectory

fun cargoHomeDir(): File {
    System.getenv("CARGO_HOME")?.takeIf { it.isNotBlank() }?.let { return File(it) }
    return File(System.getProperty("user.home"), ".cargo")
}

fun cargoExe(): String {
    val local = File(cargoHomeDir(), if (isWindows) "bin/cargo.exe" else "bin/cargo")
    return if (local.isFile) local.absolutePath else "cargo"
}

fun rustTargetForAbi(abi: String): String = when (abi) {
    "arm64-v8a" -> "aarch64-linux-android"
    "armeabi-v7a" -> "armv7-linux-androideabi"
    "x86_64" -> "x86_64-linux-android"
    "x86" -> "i686-linux-android"
    else -> error("Nepoznat Android ABI: $abi")
}

fun readSkiaBindingsVersion(): String {
    val lock = File(rustRoot, "Cargo.lock")
    if (lock.isFile) {
        val m = Regex("""name\s*=\s*"skia-bindings"\s+version\s*=\s*"([^"]+)"""").find(lock.readText())
        if (m != null) return m.groupValues[1]
    }
    return "0.157.0"
}

fun readSkiaSourceTag(skiaBindingsVer: String): String {
    val srcRoot = File(cargoHomeDir(), "registry/src")
    fun scan(): String? {
        val dirs = srcRoot.listFiles()?.filter { it.isDirectory } ?: return null
        for (idx in dirs) {
            val toml = File(idx, "skia-bindings-$skiaBindingsVer/Cargo.toml")
            if (toml.isFile) {
                val m = Regex("""(?m)^skia\s*=\s*"([^"]+)"""").find(toml.readText())
                if (m != null) return m.groupValues[1]
            }
        }
        return null
    }
    scan()?.let { return it }
    ProcessBuilder(cargoExe(), "fetch")
        .directory(rustRoot)
        .inheritIO()
        .start()
        .waitFor()
    return scan() ?: "m157.2"
}

fun downloadUrl(url: String, dest: File) {
    dest.parentFile.mkdirs()
    val tmp = File(dest.parentFile, "${dest.name}.part")
    URI(url).toURL().openStream().use { input ->
        Files.copy(input, tmp.toPath(), StandardCopyOption.REPLACE_EXISTING)
    }
    Files.move(tmp.toPath(), dest.toPath(), StandardCopyOption.REPLACE_EXISTING)
}

fun unzip(zipFile: File, destDir: File) {
    destDir.mkdirs()
    ZipInputStream(zipFile.inputStream().buffered()).use { zis ->
        var entry = zis.nextEntry
        while (entry != null) {
            val out = File(destDir, entry.name)
            val canonicalDest = destDir.canonicalPath + File.separator
            if (!out.canonicalPath.startsWith(canonicalDest)) {
                error("Neispravna putanja u zip arhivi: ${entry.name}")
            }
            if (entry.isDirectory) {
                out.mkdirs()
            } else {
                out.parentFile.mkdirs()
                out.outputStream().buffered().use { zis.copyTo(it) }
            }
            zis.closeEntry()
            entry = zis.nextEntry
        }
    }
}

fun findInPath(names: List<String>): File? {
    val pathEnv = System.getenv("PATH") ?: System.getenv("Path") ?: return null
    for (dir in pathEnv.split(File.pathSeparator).filter { it.isNotBlank() }) {
        for (n in names) {
            val f = File(dir, n)
            if (f.isFile) return f
        }
    }
    return null
}

fun ensureNinja(sdk: File): File {
    val exeName = if (isWindows) "ninja.exe" else "ninja"
    findInPath(listOf(exeName))?.let { return it }

    File(sdk, "cmake").listFiles()
        ?.filter { it.isDirectory }
        ?.sortedWith { a, b -> compareVer(b.name, a.name) }
        ?.firstNotNullOfOrNull { d -> File(d, "bin/$exeName").takeIf { it.isFile } }
        ?.let { return it }

    if (isWindows) {
        for (pf in listOfNotNull(System.getenv("ProgramFiles(x86)"), System.getenv("ProgramFiles"))) {
            val vsRoot = File(pf, "Microsoft Visual Studio")
            if (vsRoot.isDirectory) {
                vsRoot.walkTopDown().maxDepth(8)
                    .firstOrNull { it.isFile && it.name.equals("ninja.exe", ignoreCase = true) }
                    ?.let { return it }
            }
        }
        System.getenv("LOCALAPPDATA")?.let { lad ->
            val wg = File(lad, "Microsoft/WinGet/Links/ninja.exe")
            if (wg.isFile) return wg
        }
    }

    val ninjaDir = File(skiaToolsDir, "ninja")
    val bundled = File(ninjaDir, exeName)
    if (bundled.isFile) return bundled

    val zipUrl = if (isWindows) {
        "https://github.com/ninja-build/ninja/releases/download/v1.12.1/ninja-win.zip"
    } else {
        "https://github.com/ninja-build/ninja/releases/download/v1.12.1/ninja-linux.zip"
    }
    val zipFile = File(skiaToolsDir, "ninja.zip")
    logger.lifecycle("Preuzimam Ninja build alat za Skia ($zipUrl)...")
    downloadUrl(zipUrl, zipFile)
    unzip(zipFile, ninjaDir)
    zipFile.delete()
    if (!isWindows) bundled.setExecutable(true)
    return bundled
}

fun isWorkingPython3(exe: String): Boolean {
    return try {
        val p = ProcessBuilder(exe, "-c", "import ssl, tarfile, urllib.request; print('LUMO_PY_OK')")
            .redirectErrorStream(true)
            .start()
        val out = p.inputStream.bufferedReader().readText()
        p.waitFor() == 0 && out.contains("LUMO_PY_OK")
    } catch (_: Throwable) {
        false
    }
}

fun ensurePython3(): File {
    for (cand in listOf("python3", "python")) {
        findInPath(if (isWindows) listOf("$cand.exe", cand) else listOf(cand))?.let { f ->
            if (isWorkingPython3(f.absolutePath)) return f
        }
    }
    if (!isWindows) {
        error("Za prvi 32-bitni (armeabi-v7a) Skia build na Linuxu potreban je instaliran python3.")
    }
    val pyDir = File(skiaToolsDir, "py3")
    val py3Exe = File(pyDir, "python3.exe")
    if (py3Exe.isFile && isWorkingPython3(py3Exe.absolutePath)) {
        return py3Exe
    }
    val zipFile = File(skiaToolsDir, "python-embed.zip")
    val pyUrl = "https://www.python.org/ftp/python/3.12.10/python-3.12.10-embed-amd64.zip"
    logger.lifecycle("Preuzimam prenosivi Python 3.12 za Skia 32-bitni build...")
    downloadUrl(pyUrl, zipFile)
    unzip(zipFile, pyDir)
    zipFile.delete()
    // uključi site modul (inače ugrađeni Python nema exit() koji Skia skripte koriste)
    pyDir.listFiles()?.filter { it.name.endsWith("._pth") }?.forEach { pth ->
        pth.writeText(pth.readText().replace("#import site", "import site"))
    }
    val pyExe = File(pyDir, "python.exe")
    if (pyExe.isFile && !py3Exe.isFile) {
        Files.copy(pyExe.toPath(), py3Exe.toPath(), StandardCopyOption.REPLACE_EXISTING)
    }
    check(isWorkingPython3(py3Exe.absolutePath)) { "Prenosivi Python 3 nije ispravno raspakovan u $pyDir" }
    return py3Exe
}

fun ensureSkiaSource(py3: File, skiaTag: String): File {
    val srcDir = File(skiaToolsDir, "skia-$skiaTag")
    val syncedMarker = File(srcDir, ".lumo-deps-synced")
    if (syncedMarker.isFile && syncedMarker.readText().trim() == skiaTag) {
        return srcDir
    }
    val tarGz = File(skiaToolsDir, "skia-$skiaTag.tar.gz")
    if (!tarGz.isFile) {
        val url = "https://codeload.github.com/rust-skia/skia/tar.gz/$skiaTag"
        logger.lifecycle("Preuzimam Skia izvor ($skiaTag) za 32-bitni Android build...")
        downloadUrl(url, tarGz)
    }
    if (!File(srcDir, "DEPS").isFile) {
        srcDir.mkdirs()
        // Raspakivanje preko Python tarfile uz preskakanje simboličkih linkova (src/ports/fontations/Cargo.toml)
        // i infra/ foldera: standardni tar na Windows-u puca bez uključenog Developer Mode-a.
        val pyExtract = """
            import os, sys, tarfile
            tar_path, dst = sys.argv[1], sys.argv[2]
            dst_abs = os.path.abspath(dst)
            with tarfile.open(tar_path, 'r:gz') as tf:
                for m in tf.getmembers():
                    if m.issym() or m.islnk():
                        continue
                    parts = m.name.split('/', 1)
                    if len(parts) < 2 or not parts[1]:
                        continue
                    rel = parts[1]
                    if rel == 'infra' or rel.startswith('infra/'):
                        continue
                    out = os.path.abspath(os.path.join(dst_abs, rel))
                    if not (out == dst_abs or out.startswith(dst_abs + os.sep)):
                        continue
                    if m.isdir():
                        os.makedirs(out, exist_ok=True)
                    elif m.isfile():
                        os.makedirs(os.path.dirname(out), exist_ok=True)
                        f = tf.extractfile(m)
                        if f is not None:
                            with f, open(out, 'wb') as w:
                                w.write(f.read())
        """.trimIndent()
        val code = ProcessBuilder(py3.absolutePath, "-c", pyExtract, tarGz.absolutePath, srcDir.absolutePath)
            .inheritIO()
            .start()
            .waitFor()
        check(code == 0) { "Raspakivanje Skia izvora nije uspelo (kod $code)" }
    }
    logger.lifecycle("Preuzimam Skia zavisnosti (git-sync-deps, samo pri prvom 32-bitnom buildu)...")
    val pb = ProcessBuilder(py3.absolutePath, "tools/git-sync-deps")
        .directory(srcDir)
        .inheritIO()
    val env = pb.environment()
    env["GIT_SYNC_DEPS_PATH"] = File(srcDir, "DEPS").absolutePath
    env["GIT_SYNC_DEPS_SKIP_EMSDK"] = "1"
    env["PYTHONUNBUFFERED"] = "1"
    // Git na Windows-u bez core.longpaths=true puca na dugim putanjama u harfbuzz/spirv-cross
    env["GIT_CONFIG_COUNT"] = "1"
    env["GIT_CONFIG_KEY_0"] = "core.longpaths"
    env["GIT_CONFIG_VALUE_0"] = "true"
    val pathKey = env.keys.firstOrNull { it.equals("PATH", ignoreCase = true) } ?: "PATH"
    env[pathKey] = "${py3.parentFile.absolutePath}${File.pathSeparator}${env[pathKey] ?: ""}"
    val syncCode = pb.start().waitFor()
    check(syncCode == 0) { "Skia git-sync-deps nije uspeo (kod $syncCode)" }
    syncedMarker.writeText(skiaTag)
    return srcDir
}

fun packSkiaCacheArchive(py3: File, rustTarget: String, archiveFile: File) {
    val buildDir = File(rustRoot, "target/$rustTarget/release/build")
    val skiaOut = buildDir.listFiles()
        ?.filter { it.isDirectory && it.name.startsWith("skia-bindings-") }
        ?.map { File(it, "out/skia") }
        ?.filter { File(it, "libskia.a").isFile && File(it, "libskia-bindings.a").isFile && File(it, "bindings.rs").isFile }
        ?.maxByOrNull { File(it, "libskia.a").lastModified() }
        ?: return

    archiveFile.parentFile.mkdirs()
    val tmpArchive = File(archiveFile.parentFile, "${archiveFile.name}.part")
    val pyPack = """
        import os, sys, tarfile
        src_dir, out_tar = sys.argv[1], sys.argv[2]
        with tarfile.open(out_tar, 'w:gz') as tf:
            for name in sorted(os.listdir(src_dir)):
                full = os.path.join(src_dir, name)
                if os.path.isfile(full):
                    tf.add(full, arcname='skia-binaries/' + name)
    """.trimIndent()
    val code = ProcessBuilder(py3.absolutePath, "-c", pyPack, skiaOut.absolutePath, tmpArchive.absolutePath)
        .inheritIO()
        .start()
        .waitFor()
    if (code == 0 && tmpArchive.isFile) {
        Files.move(tmpArchive.toPath(), archiveFile.toPath(), StandardCopyOption.REPLACE_EXISTING)
        logger.lifecycle("Sačuvan prekompajlirani Skia paket: ${archiveFile.absolutePath}")
    } else {
        tmpArchive.delete()
    }
}

val cleanUnusedJniLibs = tasks.register("cleanUnusedJniLibs") {
    onlyIf { !skipRust }
    doLast {
        jniLibsDir.listFiles()?.filter { it.isDirectory && it.name !in abis }?.forEach {
            it.deleteRecursively()
        }
    }
}

val skiaBindingsVer: String = readSkiaBindingsVersion()

val cargoAbiTasks = abis.map { abi ->
    val safeName = abi.split('-', '_').joinToString("") { part ->
        part.replaceFirstChar { it.uppercaseChar() }
    }
    val rustTarget = rustTargetForAbi(abi)
    val cachedSkiaArchive = File(skiaBinariesDir, "skia-binaries-$skiaBindingsVer-$rustTarget.tar.gz")

    tasks.register<Exec>("cargoNdk$safeName") {
        group = "build"
        description = "Pravi liblumo_app.so (Rust) za $abi ($rustTarget)"
        workingDir = rustRoot
        onlyIf { !skipRust }
        dependsOn(cleanUnusedJniLibs)

        doFirst {
            val sdk = sdkDir.get().asFile
            val ndk = findNewestNdk(sdk)
                ?: error("U Android SDK-u (${sdk.absolutePath}) nije pronađen NDK.")

            environment("ANDROID_HOME", sdk.absolutePath)
            environment("ANDROID_SDK_ROOT", sdk.absolutePath)
            environment("ANDROID_NDK_HOME", ndk.absolutePath)
            environment("ANDROID_NDK_ROOT", ndk.absolutePath)
            // skia-bindings prosleđuje ANDROID_NDK direktno u GN navodnike: na Windows-u moraju biti '/'
            environment("ANDROID_NDK", ndk.absolutePath.replace('\\', '/'))

            // Slint-ov build traži android.jar po ANDROID_PLATFORM-u, a cargo-ndk ga postavlja na
            // --platform (26) koji obično nije instaliran: zato mu se zadaje najnoviji android.jar iz SDK-a
            File(sdk, "platforms").listFiles()
                ?.filter { File(it, "android.jar").isFile }
                ?.maxWithOrNull { a, b ->
                    compareVer(a.name.removePrefix("android-"), b.name.removePrefix("android-"))
                }
                ?.let { environment("ANDROID_JAR", File(it, "android.jar").absolutePath) }

            if (System.getenv("JAVA_HOME").isNullOrEmpty()) {
                environment("JAVA_HOME", System.getProperty("java.home"))
            }

            val extraPath = mutableListOf<String>()
            // libclang iz NDK-a za bindgen; bin folder mora biti i u PATH-u zbog pratećih DLL-ova na Windows-u
            File(ndk, "toolchains/llvm/prebuilt").listFiles()
                ?.firstOrNull { it.isDirectory }
                ?.let { File(it, "bin") }
                ?.takeIf { it.isDirectory }
                ?.let { llvmBin ->
                    environment("LIBCLANG_PATH", llvmBin.absolutePath)
                    extraPath.add(llvmBin.absolutePath)
                }

            if (cachedSkiaArchive.isFile) {
                val baseUrl = skiaBinariesDir.absolutePath.replace('\\', '/')
                environment("SKIA_BINARIES_URL", "file://$baseUrl/skia-binaries-{tag}-$rustTarget.tar.gz")
            } else if (abi == "armeabi-v7a" || abi == "x86") {
                // Nema zvaničnog prekompajliranog Skia paketa za 32-bitni Android -> lokalni build + keširanje
                val ninja = ensureNinja(sdk)
                val py3 = ensurePython3()
                val skiaTag = readSkiaSourceTag(skiaBindingsVer)
                val skiaSrc = ensureSkiaSource(py3, skiaTag)
                environment("SKIA_SOURCE_DIR", skiaSrc.absolutePath)
                environment("SKIA_NINJA_COMMAND", ninja.absolutePath)
                environment("PYTHON", py3.absolutePath)
                extraPath.add(0, ninja.parentFile.absolutePath)
                extraPath.add(0, py3.parentFile.absolutePath)
            }

            if (extraPath.isNotEmpty()) {
                val pathKey = environment.keys.firstOrNull { it.equals("PATH", ignoreCase = true) } ?: "PATH"
                val curPath = environment[pathKey]?.toString() ?: System.getenv(pathKey) ?: ""
                environment(pathKey, (extraPath + curPath).filter { it.isNotBlank() }.joinToString(File.pathSeparator))
            }
        }

        commandLine(
            cargoExe(), "ndk",
            "--platform", "26",
            "-t", abi,
            "-o", jniLibsDir.absolutePath,
            "build", "--release", "-p", "lumo", "--lib"
        )

        doLast {
            if ((abi == "armeabi-v7a" || abi == "x86") && !cachedSkiaArchive.isFile) {
                runCatching {
                    val py3 = ensurePython3()
                    packSkiaCacheArchive(py3, rustTarget, cachedSkiaArchive)
                }.onFailure {
                    logger.warn("Keširanje Skia paketa nije uspelo (build se nastavlja): ${it.message}")
                }
            }
        }
    }
}

// Sekvencijalno izvršavanje po ABI-ju (da dva cargo procesa ne čekaju jedan drugog na Cargo bravi)
for (i in 1 until cargoAbiTasks.size) {
    cargoAbiTasks[i].configure {
        mustRunAfter(cargoAbiTasks[i - 1])
    }
}

val cargoNdk = tasks.register("cargoNdk") {
    group = "build"
    description = "Pravi liblumo_app.so (Rust) za izabrane Android ABI-je: ${abis.joinToString(", ")}"
    dependsOn(cargoAbiTasks)
}

tasks.named("preBuild") {
    dependsOn(cargoNdk)
}
