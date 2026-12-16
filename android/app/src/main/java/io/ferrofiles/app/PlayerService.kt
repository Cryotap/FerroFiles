package io.ferrofiles.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.MediaMetadataRetriever
import android.media.MediaPlayer
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.os.PowerManager
import android.widget.Toast

/** Something to play: a file, or an address another app handed over. */
class Track(val uri: Uri, val name: String)

/**
 * Plays music, and keeps playing when FerroFiles is not on screen. The notification and
 * lock screen controls, headset buttons and the bar in the app all end up here.
 */
class PlayerService : Service() {
    companion object {
        /** The running player, if any. The screen lives in the same process. */
        var current: PlayerService? = null
            private set

        // Handed over directly: a long list of songs is too big to put in an Intent.
        private var queue = listOf<Track>()
        private var queueAt = 0

        private const val PLAY = "play"
        private const val TOGGLE = "toggle"
        private const val NEXT = "next"
        private const val PREVIOUS = "previous"
        private const val CLOSE = "close"
        private const val CHANNEL = "music"
        private const val NOTE = 1

        fun start(context: Context, songs: List<Track>, at: Int) {
            queue = songs
            queueAt = at
            context.startForegroundService(Intent(context, PlayerService::class.java).setAction(PLAY))
        }
    }

    private var songs = listOf<Track>()
    private var index = 0
    private var player: MediaPlayer? = null
    private var ready = false
    private var resumeAfter = false
    private var artist = ""

    var title = ""
        private set
    val playing get() = ready && player?.isPlaying == true
    val position get() = if (ready) player?.currentPosition ?: 0 else 0
    val duration get() = if (ready) player?.duration ?: 0 else 0

    private lateinit var audio: AudioManager
    private lateinit var session: MediaSession
    private lateinit var focus: AudioFocusRequest
    private val sound = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build()

    // Headphones pulled out: do not carry on through the speaker.
    private val unplugged = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) = pause()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        current = this
        audio = getSystemService(Context.AUDIO_SERVICE) as AudioManager
        focus = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN).setAudioAttributes(sound)
            .setOnAudioFocusChangeListener { change -> focusChanged(change) }.build()
        session = MediaSession(this, "FerroFiles")
        session.setCallback(object : MediaSession.Callback() {
            override fun onPlay() = resume()
            override fun onPause() = pause()
            override fun onSkipToNext() = skip(1)
            override fun onSkipToPrevious() = skip(-1)
            override fun onSeekTo(pos: Long) = seekTo(pos.toInt())
            override fun onStop() = close()
            override fun onCustomAction(action: String, extras: Bundle?) {
                if (action == CLOSE) close()
            }
        })
        session.isActive = true
        getSystemService(NotificationManager::class.java)
            .createNotificationChannel(NotificationChannel(CHANNEL, tr("Music"), NotificationManager.IMPORTANCE_LOW))
        registerReceiver(unplugged, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY))
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            PLAY -> if (queue.isNotEmpty()) {
                songs = queue
                index = queueAt.coerceIn(0, songs.size - 1)
                title = songs[index].name
                // Android stops the app unless the notification appears promptly.
                if (Build.VERSION.SDK_INT >= 29) {
                    startForeground(NOTE, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
                } else {
                    startForeground(NOTE, notification())
                }
                load(index)
            }
            TOGGLE -> if (playing) pause() else resume()
            NEXT -> skip(1)
            PREVIOUS -> skip(-1)
            CLOSE -> close()
        }
        if (songs.isEmpty()) stopSelf()
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        unregisterReceiver(unplugged)
        release()
        session.release()
        audio.abandonAudioFocusRequest(focus)
        current = null
        super.onDestroy()
    }

    private fun release() {
        ready = false
        player?.release()
        player = null
    }

    private fun load(at: Int) {
        release()
        index = at
        val song = songs[at]
        title = song.name
        artist = ""
        try {
            val tags = MediaMetadataRetriever()
            try {
                tags.setDataSource(this, song.uri)
                title = tags.extractMetadata(MediaMetadataRetriever.METADATA_KEY_TITLE)?.takeIf { it.isNotBlank() } ?: song.name
                artist = tags.extractMetadata(MediaMetadataRetriever.METADATA_KEY_ARTIST) ?: ""
            } finally {
                tags.release()
            }
        } catch (e: Exception) {
            // No readable tags; the file name will do.
        }
        val p = MediaPlayer()
        player = p
        p.setOnPreparedListener {
            ready = true
            resume()
        }
        p.setOnCompletionListener {
            if (index + 1 < songs.size) load(index + 1) else update()
        }
        p.setOnErrorListener { _, _, _ ->
            cannotPlay(song)
            true
        }
        try {
            // Keep the processor awake while the screen is off.
            p.setWakeMode(applicationContext, PowerManager.PARTIAL_WAKE_LOCK)
            p.setAudioAttributes(sound)
            p.setDataSource(this, song.uri)
            p.prepareAsync()
            update()
        } catch (e: Exception) {
            cannotPlay(song)
        }
    }

    private fun cannotPlay(song: Track) {
        Toast.makeText(this, tr("Cannot play %s", song.name), Toast.LENGTH_LONG).show()
        close()
    }

    private fun focusChanged(change: Int) {
        when (change) {
            AudioManager.AUDIOFOCUS_GAIN -> if (resumeAfter) resume()
            // A call or a voice prompt: carry on afterwards.
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT, AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                val was = playing
                pause()
                resumeAfter = was
            }
            AudioManager.AUDIOFOCUS_LOSS -> pause()
        }
    }

    fun toggle() = if (playing) pause() else resume()

    fun pause() {
        resumeAfter = false
        if (playing) {
            player?.pause()
            update()
        }
    }

    fun resume() {
        resumeAfter = false
        if (ready && audio.requestAudioFocus(focus) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
            player?.start()
            update()
        }
    }

    fun skip(step: Int) {
        if (index + step in songs.indices) load(index + step)
    }

    fun seekTo(ms: Int) {
        if (ready) {
            player?.seekTo(ms)
            update()
        }
    }

    fun close() {
        release()
        songs = emptyList()
        current = null
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    /** Tell the lock screen and notification what is happening now. */
    private fun update() {
        if (songs.isEmpty()) return
        session.setMetadata(
            MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, title)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, artist)
                .putLong(MediaMetadata.METADATA_KEY_DURATION, duration.toLong())
                .build()
        )
        val actions = PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE or
            PlaybackState.ACTION_SKIP_TO_NEXT or PlaybackState.ACTION_SKIP_TO_PREVIOUS or
            PlaybackState.ACTION_SEEK_TO or PlaybackState.ACTION_STOP
        session.setPlaybackState(
            PlaybackState.Builder()
                .setActions(actions)
                .setState(if (playing) PlaybackState.STATE_PLAYING else PlaybackState.STATE_PAUSED,
                    position.toLong(), if (playing) 1f else 0f)
                .addCustomAction(PlaybackState.CustomAction.Builder(CLOSE, tr("Close"), android.R.drawable.ic_menu_close_clear_cancel).build())
                .build()
        )
        getSystemService(NotificationManager::class.java).notify(NOTE, notification())
    }

    private fun notification(): Notification {
        fun button(icon: Int, label: String, action: String) = Notification.Action.Builder(
            Icon.createWithResource(this, icon), tr(label),
            PendingIntent.getService(this, 0, Intent(this, PlayerService::class.java).setAction(action), PendingIntent.FLAG_IMMUTABLE),
        ).build()
        val open = PendingIntent.getActivity(this, 0,
            Intent(this, MainActivity::class.java).setAction(Intent.ACTION_MAIN), PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.ic_media_play)
            .setContentTitle(title)
            .setContentText(artist)
            .setContentIntent(open)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setOnlyAlertOnce(true)
            .addAction(button(android.R.drawable.ic_media_previous, "Previous", PREVIOUS))
            .addAction(button(if (playing) android.R.drawable.ic_media_pause else android.R.drawable.ic_media_play,
                if (playing) "Pause" else "Play", TOGGLE))
            .addAction(button(android.R.drawable.ic_media_next, "Next", NEXT))
            .addAction(button(android.R.drawable.ic_menu_close_clear_cancel, "Close", CLOSE))
            .setStyle(Notification.MediaStyle().setMediaSession(session.sessionToken).setShowActionsInCompactView(0, 1, 2))
            .build()
    }
}
