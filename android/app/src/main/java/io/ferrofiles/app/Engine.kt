package io.ferrofiles.app

import java.io.ByteArrayOutputStream
import kotlin.concurrent.thread

/** One run of the Rust program. Every file operation in the app goes through here. */
class Engine(private val binary: String, private val home: String) {
    class Output(val code: Int, val text: String, val error: String)

    class Call {
        @Volatile private var process: Process? = null
        @Volatile var cancelled = false
            private set

        /** The program watches its input: a line on it means stop and clean up. */
        fun cancel() {
            cancelled = true
            try {
                process?.outputStream?.run { write('\n'.code); flush() }
            } catch (e: Exception) {
                // It has already finished.
            }
        }

        internal fun attach(p: Process) {
            process = p
            if (cancelled) cancel()
        }
    }

    /** Blocks, so call it off the main thread. */
    fun run(
        args: List<String>,
        password: String = "",
        call: Call? = null,
        progress: ((Long, Long) -> Unit)? = null,
    ): Output = try {
        val command = mutableListOf(binary)
        if (progress != null) command += "--progress"
        command += args
        val builder = ProcessBuilder(command)
        // HOME makes the program refuse to delete the storage root. The password
        // goes here rather than on the command line, where others could see it.
        builder.environment()["HOME"] = home
        builder.environment()["FZ_PASSWORD"] = password
        val process = builder.start()
        call?.attach(process)
        val errors = StringBuilder()
        val reader = thread {
            process.errorStream.bufferedReader().forEachLine { line ->
                if (line.startsWith("P\t")) {
                    val parts = line.split('\t')
                    progress?.invoke(parts.getOrNull(1)?.toLongOrNull() ?: 0, parts.getOrNull(2)?.toLongOrNull() ?: 0)
                } else if (errors.length < 8_000) {
                    errors.appendLine(line)
                }
            }
        }
        val out = ByteArrayOutputStream()
        process.inputStream.use { it.copyTo(out) }
        val code = process.waitFor()
        reader.join()
        process.outputStream.close()
        Output(code, out.toString("UTF-8"), errors.toString().trim())
    } catch (e: Exception) {
        Output(2, "", e.message ?: "unknown error")
    }
}
