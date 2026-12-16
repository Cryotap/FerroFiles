package io.ferrofiles.app

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
import android.text.TextUtils
import android.text.format.DateUtils
import android.view.Gravity
import android.view.View
import android.view.WindowInsets
import android.widget.*
import java.io.File

/** A full screen video player, for files in FerroFiles and videos other apps hand to it. */
class VideoActivity : Activity() {
    companion object {
        // Handed over directly: a long list is too big to put in an Intent.
        private var queue = listOf<Track>()

        fun start(context: Context, videos: List<File>, at: Int) {
            queue = videos.map { Track(Uri.fromFile(it), it.name) }
            context.startActivity(Intent(context, VideoActivity::class.java).putExtra("at", at))
        }
    }

    private lateinit var videos: List<Track>
    private var index = 0
    private var resumeAt = 0
    private var wasPlaying = true
    private var seeking = false

    private lateinit var video: VideoView
    private lateinit var heading: TextView
    private lateinit var controls: FrameLayout
    private lateinit var seek: SeekBar
    private lateinit var now: TextView
    private lateinit var total: TextView
    private lateinit var playButton: ImageView
    private lateinit var palette: Palette

    private val main = Handler(Looper.getMainLooper())
    private val hide = Runnable { if (video.isPlaying && !seeking) showControls(false) }
    private val tick = object : Runnable {
        override fun run() {
            if (!seeking) {
                seek.progress = video.currentPosition
                now.text = clock(video.currentPosition)
            }
            playButton.setImageDrawable(Glyph(if (video.isPlaying) "pause" else "play", Color.WHITE, dp(34)))
            main.postDelayed(this, 300)
        }
    }

    private fun dp(n: Int) = (n * resources.displayMetrics.density).toInt()
    private fun clock(ms: Int) = DateUtils.formatElapsedTime((ms.coerceAtLeast(0) / 1000).toLong())

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        palette = Palette(this)
        val given = intent.data
        videos = if (given != null) listOf(Track(given, nameOf(given))) else queue
        if (videos.isEmpty()) return finish()
        index = (state?.getInt("index") ?: intent.getIntExtra("at", 0)).coerceIn(0, videos.size - 1)
        resumeAt = state?.getInt("position") ?: 0
        setContentView(layout())
        load(resumeAt)
    }

    private fun nameOf(uri: Uri): String {
        try {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                if (it.moveToFirst()) return it.getString(0) ?: tr("Video")
            }
        } catch (e: Exception) {
            // Some sources do not say.
        }
        return uri.lastPathSegment ?: tr("Video")
    }

    private fun button(glyph: String, size: Int, label: String, click: () -> Unit) = ImageView(this).apply {
        setImageDrawable(Glyph(glyph, Color.WHITE, dp(size)))
        scaleType = ImageView.ScaleType.CENTER
        contentDescription = tr(label)
        if (glyph == "back" && resources.configuration.layoutDirection == View.LAYOUT_DIRECTION_RTL) scaleX = -1f
        background = pressable(null, dp(32), Palette(context))
        minimumWidth = dp(64)
        minimumHeight = dp(56)
        setOnClickListener {
            click()
            hideLater()
        }
    }

    private fun shade(fromTop: Boolean) = GradientDrawable(
        if (fromTop) GradientDrawable.Orientation.TOP_BOTTOM else GradientDrawable.Orientation.BOTTOM_TOP,
        intArrayOf(0xCC000000.toInt(), 0x00000000),
    )

    private fun layout(): View {
        video = VideoView(this)
        heading = TextView(this).apply {
            setTextColor(Color.WHITE)
            textSize = 16f
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.MIDDLE
        }
        val top = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(4), dp(8), dp(16), dp(24))
            background = shade(true)
            addView(button("back", 24, "Back") { finish() })
            addView(heading, LinearLayout.LayoutParams(0, -2, 1f))
        }
        now = TextView(this).apply { setTextColor(Color.WHITE); textSize = 12f }
        total = TextView(this).apply { setTextColor(Color.WHITE); textSize = 12f }
        seek = SeekBar(this).apply {
            progressTintList = ColorStateList.valueOf(Color.WHITE)
            thumbTintList = ColorStateList.valueOf(Color.WHITE)
            setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                override fun onProgressChanged(bar: SeekBar, position: Int, fromUser: Boolean) {
                    if (fromUser) {
                        video.seekTo(position)
                        now.text = clock(position)
                    }
                }
                override fun onStartTrackingTouch(bar: SeekBar) {
                    seeking = true
                }
                override fun onStopTrackingTouch(bar: SeekBar) {
                    seeking = false
                    hideLater()
                }
            })
        }
        playButton = button("pause", 34, "Play or pause") { if (video.isPlaying) video.pause() else video.start() }
        val times = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(now)
            addView(seek, LinearLayout.LayoutParams(0, -2, 1f))
            addView(total)
        }
        val buttons = LinearLayout(this).apply {
            gravity = Gravity.CENTER
            addView(button("previous", 26, "Previous") { skip(-1) })
            addView(playButton)
            addView(button("next", 26, "Next") { skip(1) })
            addView(button("rotate", 24, "Rotate") {
                val wide = resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
                requestedOrientation = if (wide) ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
                else ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            })
        }
        val bottom = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(32), dp(16), dp(16))
            background = shade(false)
            addView(times)
            addView(buttons)
        }
        controls = FrameLayout(this).apply {
            addView(top, FrameLayout.LayoutParams(-1, -2, Gravity.TOP))
            addView(bottom, FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM))
        }
        return FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            keepScreenOn = true
            addView(video, FrameLayout.LayoutParams(-1, -1, Gravity.CENTER))
            addView(controls)
            // The picture fills the screen; the controls stay clear of the system bars.
            if (Build.VERSION.SDK_INT >= 35) setOnApplyWindowInsetsListener { _, insets ->
                val edge = insets.getInsetsIgnoringVisibility(
                    WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
                controls.setPadding(edge.left, edge.top, edge.right, edge.bottom)
                insets
            }
            setOnClickListener { showControls(controls.visibility != View.VISIBLE) }
        }
    }

    private fun load(from: Int) {
        val track = videos[index]
        heading.text = track.name
        video.setOnPreparedListener {
            seek.max = video.duration
            total.text = clock(video.duration)
            if (from > 0) video.seekTo(from)
            if (wasPlaying) video.start()
            hideLater()
        }
        video.setOnCompletionListener { if (index + 1 < videos.size) skip(1) else showControls(true) }
        video.setOnErrorListener { _, _, _ ->
            Toast.makeText(this, tr("This phone cannot play %s", track.name), Toast.LENGTH_LONG).show()
            finish()
            true
        }
        video.setVideoURI(track.uri)
    }

    private fun skip(step: Int) {
        if (index + step !in videos.indices) return
        index += step
        wasPlaying = true
        showControls(true)
        load(0)
    }

    private fun showControls(show: Boolean) {
        controls.visibility = if (show) View.VISIBLE else View.GONE
        fullScreen(!show)
        if (show) hideLater()
    }

    private fun hideLater() {
        main.removeCallbacks(hide)
        main.postDelayed(hide, 3_500)
    }

    /** Hide the status and navigation bars while only the picture is showing. */
    @Suppress("DEPRECATION")
    private fun fullScreen(on: Boolean) {
        window.decorView.systemUiVisibility =
            if (on) View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY or View.SYSTEM_UI_FLAG_FULLSCREEN or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
            else 0
    }

    override fun onResume() {
        super.onResume()
        if (!::video.isInitialized) return
        if (resumeAt > 0) video.seekTo(resumeAt)
        if (wasPlaying) video.start()
        main.post(tick)
    }

    override fun onPause() {
        main.removeCallbacks(tick)
        main.removeCallbacks(hide)
        if (::video.isInitialized) {
            wasPlaying = video.isPlaying
            resumeAt = video.currentPosition
            video.pause()
        }
        super.onPause()
    }

    override fun onSaveInstanceState(out: Bundle) {
        super.onSaveInstanceState(out)
        out.putInt("index", index)
        out.putInt("position", resumeAt)
    }
}
