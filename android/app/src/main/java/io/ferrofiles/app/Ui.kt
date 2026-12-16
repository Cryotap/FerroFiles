package io.ferrofiles.app

import android.content.Context
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorFilter
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable

/** The colours of the app, following the phone's light or dark setting. */
class Palette(context: Context) {
    val dark = context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
    private fun pick(light: Long, night: Long) = (if (dark) night else light).toInt()

    val background = pick(0xFFFBFBFD, 0xFF101216)
    val surface = pick(0xFFF1F3F7, 0xFF1A1D23)
    val text = pick(0xFF171A1F, 0xFFE8EAEE)
    val muted = pick(0xFF676E7A, 0xFF969DA8)
    val accent = pick(0xFF2F62D9, 0xFF8AB0FF)
    val onAccent = pick(0xFFFFFFFF, 0xFF0B1D45)
    val soft = pick(0xFFE0E8FB, 0xFF233150)

    val folder = accent
    val archive = pick(0xFFB26A00, 0xFFE9B35C)
    val image = pick(0xFF1F8A5B, 0xFF6BD3A4)
    val video = pick(0xFFC0364F, 0xFFF08A9C)
    val audio = pick(0xFF7A4CC2, 0xFFBE9BF5)
    val app = pick(0xFF00808A, 0xFF62CFD8)
}

// The argument must not be called "color": inside apply that means the drawable's own.
fun rounded(fill: Int, radius: Int) = GradientDrawable().apply {
    setColor(fill)
    cornerRadius = radius.toFloat()
}

/** [content] with a touch ripple of the same rounded shape. */
fun pressable(content: Drawable?, radius: Int, palette: Palette): Drawable =
    RippleDrawable(ColorStateList.valueOf(if (palette.dark) 0x33FFFFFF else 0x22000000), content, rounded(Color.WHITE, radius))

/** A line icon drawn from path data on a 24 by 24 grid, so it stays sharp at any size. */
class Glyph(name: String, ink: Int, private val pixels: Int) : Drawable() {
    private val path = parse(SHAPES.getValue(name))
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = ink
        style = if (name in FILLED) Paint.Style.FILL_AND_STROKE else Paint.Style.STROKE
        strokeWidth = if (name == "more") 2.6f else 1.7f
        strokeCap = Paint.Cap.ROUND
        strokeJoin = Paint.Join.ROUND
    }

    override fun draw(canvas: Canvas) {
        val scale = minOf(bounds.width(), bounds.height()) / 24f
        canvas.save()
        canvas.translate(bounds.exactCenterX() - 12 * scale, bounds.exactCenterY() - 12 * scale)
        canvas.scale(scale, scale)
        canvas.drawPath(path, paint)
        canvas.restore()
    }

    override fun getIntrinsicWidth() = pixels
    override fun getIntrinsicHeight() = pixels
    override fun setAlpha(alpha: Int) {
        paint.alpha = alpha
    }
    override fun setColorFilter(filter: ColorFilter?) {
        paint.colorFilter = filter
    }
    @Deprecated("Deprecated in Java")
    override fun getOpacity() = PixelFormat.TRANSLUCENT

    private fun parse(data: String): Path {
        val tokens = Regex("""[MLHVCQZ]|-?\d+(\.\d+)?""").findAll(data).map { it.value }.toList()
        val out = Path()
        var i = 0
        var command = "M"
        var x = 0f
        var y = 0f
        fun next() = tokens[i++].toFloat()
        while (i < tokens.size) {
            if (tokens[i][0].isLetter()) command = tokens[i++]
            when (command) {
                "M" -> { x = next(); y = next(); out.moveTo(x, y); command = "L" }
                "L" -> { x = next(); y = next(); out.lineTo(x, y) }
                "H" -> { x = next(); out.lineTo(x, y) }
                "V" -> { y = next(); out.lineTo(x, y) }
                "C" -> {
                    val a = next(); val b = next(); val c = next(); val d = next()
                    x = next(); y = next()
                    out.cubicTo(a, b, c, d, x, y)
                }
                "Q" -> {
                    val a = next(); val b = next()
                    x = next(); y = next()
                    out.quadTo(a, b, x, y)
                }
                "Z" -> out.close()
            }
        }
        return out
    }

    private companion object {
        val FILLED = setOf("play", "pause", "previous", "next")
        private const val FOLDER = "M3 7 Q3 5 5 5 H9 L11.5 7.5 H19 Q21 7.5 21 9.5 V17 Q21 19 19 19 H5 Q3 19 3 17 Z"
        private const val SHEET = "M7 3 H14 L19 8 V19 Q19 21 17 21 H7 Q5 21 5 19 V5 Q5 3 7 3 Z M14 3 V8 H19"
        val SHAPES = mapOf(
            "back" to "M19 12 H5 M11 6 L5 12 L11 18",
            "forward" to "M5 12 H19 M13 6 L19 12 L13 18",
            "search" to "M11 4 C7.1 4 4 7.1 4 11 C4 14.9 7.1 18 11 18 C14.9 18 18 14.9 18 11 C18 7.1 14.9 4 11 4 Z M16.2 16.2 L20.5 20.5",
            "more" to "M12 5 L12 5.01 M12 12 L12 12.01 M12 19 L12 19.01",
            "folder" to FOLDER,
            "new-folder" to "$FOLDER M12 10.5 V16 M9.25 13.25 H14.75",
            "file" to "$SHEET M8.5 13 H15.5 M8.5 16.5 H13",
            "archive" to "M4 4 H20 V8.5 H4 Z M5.5 8.5 V19 Q5.5 20 6.5 20 H17.5 Q18.5 20 18.5 19 V8.5 M10 12 H14",
            "image" to "M5 4 H19 Q21 4 21 6 V18 Q21 20 19 20 H5 Q3 20 3 18 V6 Q3 4 5 4 Z M3.5 17 L9 11.5 L14 16.5 L16.5 14 L20.5 18 M15.5 8.5 L15.5 8.51",
            "video" to "M4 6 H14 Q16 6 16 8 V16 Q16 18 14 18 H4 Q2 18 2 16 V8 Q2 6 4 6 Z M16 10.5 L22 7 V17 L16 13.5",
            "music" to "M9 18 V5 L20 3 V16 M9 18 C9 19.7 7.7 21 6 21 C4.3 21 3 19.9 3 18.5 C3 17 4.3 16 6 16 C7.7 16 9 16.8 9 18 Z M20 16 C20 17.7 18.7 19 17 19 C15.3 19 14 17.9 14 16.5 C14 15 15.3 14 17 14 C18.7 14 20 14.8 20 16 Z",
            "package" to "M12 3 L20 7.5 V16.5 L12 21 L4 16.5 V7.5 Z M4 7.5 L12 12 L20 7.5 M12 12 V21",
            "check" to "M5 12.5 L10 17.5 L19 7",
            "checked" to "M12 3 C7 3 3 7 3 12 C3 17 7 21 12 21 C17 21 21 17 21 12 C21 7 17 3 12 3 Z M8 12.5 L11 15.5 L16 9.5",
            "close" to "M6 6 L18 18 M18 6 L6 18",
            "phone" to "M8 3 H16 Q18 3 18 5 V19 Q18 21 16 21 H8 Q6 21 6 19 V5 Q6 3 8 3 Z M11 18 H13",
            "download" to "M12 4 V15 M7 10.5 L12 15.5 L17 10.5 M5 20 H19",
            "camera" to "M3 9 Q3 7 5 7 H8 L9.5 4.5 H14.5 L16 7 H19 Q21 7 21 9 V17 Q21 19 19 19 H5 Q3 19 3 17 Z M12 9.5 C10.1 9.5 8.5 11.1 8.5 13 C8.5 14.9 10.1 16.5 12 16.5 C13.9 16.5 15.5 14.9 15.5 13 C15.5 11.1 13.9 9.5 12 9.5 Z",
            "film" to "M4 4 H20 V20 H4 Z M8 4 V20 M16 4 V20 M4 9 H8 M4 15 H8 M16 9 H20 M16 15 H20",
            "trash" to "M4 7 H20 M9 7 V4 H15 V7 M6 7 L7 20 H17 L18 7 M10 11 V16 M14 11 V16",
            "card" to "M10 3 H17 Q18 3 18 4 V20 Q18 21 17 21 H7 Q6 21 6 20 V7 Z M10 7 V9.5 M12.75 7 V9.5 M15.5 7 V9.5",
            "copy" to "M9 9 H19 Q20 9 20 10 V20 Q20 21 19 21 H9 Q8 21 8 20 V10 Q8 9 9 9 Z M5 15 Q4 15 4 14 V4 Q4 3 5 3 H15 Q16 3 16 4 V5",
            "cut" to "M6 4 C4.6 4 3.5 5.1 3.5 6.5 C3.5 7.9 4.6 9 6 9 C7.4 9 8.5 7.9 8.5 6.5 C8.5 5.1 7.4 4 6 4 Z M6 15 C4.6 15 3.5 16.1 3.5 17.5 C3.5 18.9 4.6 20 6 20 C7.4 20 8.5 18.9 8.5 17.5 C8.5 16.1 7.4 15 6 15 Z M8 8 L20 18 M8 16 L20 6",
            "paste" to "M9 5 H6 Q5 5 5 6 V20 Q5 21 6 21 H18 Q19 21 19 20 V6 Q19 5 18 5 H15 M9 3 H15 V7 H9 Z",
            "extract" to "M4 10 V19 Q4 20 5 20 H19 Q20 20 20 19 V10 M12 15 V3 M8 7 L12 3 L16 7",
            "restore" to "M4 10 C5 6.5 8.2 4 12 4 C16.4 4 20 7.6 20 12 C20 16.4 16.4 20 12 20 C8.5 20 5.5 17.8 4.4 14.7 M3.5 5 L4 10 L9 9.5",
            "rotate" to "M7 4 H13 Q15 4 15 6 V18 Q15 20 13 20 H7 Q5 20 5 18 V6 Q5 4 7 4 Z M18 8 Q21 12 18 16",
            "play" to "M8 5 L19 12 L8 19 Z",
            "pause" to "M7 5 H9.5 V19 H7 Z M14.5 5 H17 V19 H14.5 Z",
            "previous" to "M18 6 L9 12 L18 18 Z M6 6 H7 V18 H6 Z",
            "next" to "M6 6 L15 12 L6 18 Z M17 6 H18 V18 H17 Z",
        )
    }
}

private val NOT_NAME = Regex("[^a-z0-9]+")

/**
 * The text in the phone's language. Every English string in the app is also an entry in
 * res/values/strings.xml, named after the words, so this finds the translation by looking
 * up that name. Text with no entry, such as a message from the engine, is shown as it is.
 * Placeholders (%s, %d) are filled from [args].
 */
fun Context.tr(text: String, vararg args: Any): String {
    val id = resources.getIdentifier("s_" + text.lowercase().replace(NOT_NAME, "_").trim('_'), "string", packageName)
    val shown = if (id != 0) resources.getString(id) else text
    return if (args.isEmpty()) shown else String.format(shown, *args)
}
