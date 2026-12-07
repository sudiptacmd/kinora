package io.github.sudiptacmd.kinora.service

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
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Build
import android.os.IBinder
import io.github.sudiptacmd.kinora.KinoraApp
import io.github.sudiptacmd.kinora.MainActivity
import io.github.sudiptacmd.kinora.R
import io.github.sudiptacmd.kinora.core.PlayState
import io.github.sudiptacmd.kinora.core.PlayerController
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/**
 * Foreground media-playback service: lock-screen and notification controls (MediaSession), audio focus, and
 * pausing when headphones are unplugged. Started when playback opens, stopped when it closes.
 */
class PlaybackService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private lateinit var session: MediaSession
    private lateinit var player: PlayerController
    private lateinit var audio: AudioManager
    private var focus: AudioFocusRequest? = null
    private var pausedByFocus = false
    private var foreground = false
    private var lastTitle: String? = null

    private val noisy = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) player.pause()
        }
    }

    override fun onCreate() {
        super.onCreate()
        player = (application as KinoraApp).player
        audio = getSystemService(AUDIO_SERVICE) as AudioManager
        val manager = getSystemService(NOTIFICATION_SERVICE) as NotificationManager
        manager.createNotificationChannel(NotificationChannel(CHANNEL, "Playback", NotificationManager.IMPORTANCE_LOW).apply {
            setShowBadge(false)
        })
        session = MediaSession(this, "Kinora").apply {
            setCallback(object : MediaSession.Callback() {
                override fun onPlay() = player.play()
                override fun onPause() = player.pause()
                override fun onSeekTo(pos: Long) = player.seekTo(pos * 1000)
                override fun onFastForward() = player.seekBy(10_000_000)
                override fun onRewind() = player.seekBy(-10_000_000)
                override fun onStop() { player.stop(); stopSelf() }
            })
            isActive = true
        }
        registerReceiver(noisy, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY), RECEIVER_NOT_EXPORTED)
        scope.launch {
            player.state.collect { s ->
                if (s.state == PlayState.Idle) { stopSelf(); return@collect }
                if (s.state == PlayState.Playing) requestFocus()
                publish(s)
            }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_TOGGLE -> player.toggle()
            ACTION_STOP -> { player.stop(); stopSelf() }
        }
        if (!foreground) publish(player.state.value)
        return START_NOT_STICKY
    }

    private fun publish(s: io.github.sudiptacmd.kinora.core.PlayerState) {
        val playing = s.state == PlayState.Playing || s.state == PlayState.Buffering
        session.setPlaybackState(
            PlaybackState.Builder()
                .setActions(
                    PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE or
                        PlaybackState.ACTION_SEEK_TO or PlaybackState.ACTION_FAST_FORWARD or PlaybackState.ACTION_REWIND or PlaybackState.ACTION_STOP,
                )
                .setState(
                    when {
                        s.state == PlayState.Buffering || s.state == PlayState.Loading -> PlaybackState.STATE_BUFFERING
                        playing -> PlaybackState.STATE_PLAYING
                        else -> PlaybackState.STATE_PAUSED
                    },
                    player.positionUs() / 1000,
                    if (playing) s.rate else 0f,
                )
                .build(),
        )
        if (s.title != lastTitle || s.durationUs > 0) {
            lastTitle = s.title
            session.setMetadata(
                MediaMetadata.Builder()
                    .putString(MediaMetadata.METADATA_KEY_TITLE, s.title ?: "Kinora")
                    .putLong(MediaMetadata.METADATA_KEY_DURATION, if (s.durationUs > 0) s.durationUs / 1000 else -1)
                    .build(),
            )
        }
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val toggle = PendingIntent.getService(
            this, 1, Intent(this, PlaybackService::class.java).setAction(ACTION_TOGGLE), PendingIntent.FLAG_IMMUTABLE,
        )
        val close = PendingIntent.getService(
            this, 2, Intent(this, PlaybackService::class.java).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_film)
            .setContentTitle(s.title ?: "Kinora")
            .setContentIntent(open)
            .setOngoing(playing)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .addAction(Notification.Action.Builder(null, if (playing) "Pause" else "Play", toggle).build())
            .addAction(Notification.Action.Builder(null, "Close", close).build())
            .setStyle(Notification.MediaStyle().setMediaSession(session.sessionToken).setShowActionsInCompactView(0))
            .build()
        if (!foreground) {
            if (Build.VERSION.SDK_INT >= 29) startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
            else startForeground(NOTIFICATION_ID, notification)
            foreground = true
        } else {
            (getSystemService(NOTIFICATION_SERVICE) as NotificationManager).notify(NOTIFICATION_ID, notification)
        }
    }

    private fun requestFocus() {
        if (focus != null) return
        val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_MOVIE).build())
            .setOnAudioFocusChangeListener { change ->
                when (change) {
                    AudioManager.AUDIOFOCUS_LOSS -> { pausedByFocus = false; player.pause() }
                    AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> { pausedByFocus = player.state.value.state == PlayState.Playing; player.pause() }
                    AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> player.setVolume(0.3f)
                    AudioManager.AUDIOFOCUS_GAIN -> { player.setVolume(1f); if (pausedByFocus) { pausedByFocus = false; player.play() } }
                }
            }
            .build()
        focus = request
        audio.requestAudioFocus(request)
    }

    override fun onDestroy() {
        focus?.let { audio.abandonAudioFocusRequest(it) }
        runCatching { unregisterReceiver(noisy) }
        session.release()
        scope.cancel()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    companion object {
        private const val CHANNEL = "playback"
        private const val NOTIFICATION_ID = 1
        const val ACTION_TOGGLE = "io.github.sudiptacmd.kinora.TOGGLE"
        const val ACTION_STOP = "io.github.sudiptacmd.kinora.STOP"

        fun start(context: Context) {
            context.startForegroundService(Intent(context, PlaybackService::class.java))
        }
    }
}
