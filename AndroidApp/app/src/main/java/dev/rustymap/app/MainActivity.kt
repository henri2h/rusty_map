package dev.rustymap.app

import android.Manifest
import android.annotation.SuppressLint
import android.app.NativeActivity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.hardware.GeomagneticField
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.location.Location
import android.media.AudioManager
import android.media.ToneGenerator
import android.os.Build
import android.location.LocationListener
import android.location.LocationManager
import android.location.LocationRequest
import android.net.Uri
import android.os.Bundle
import android.view.HapticFeedbackConstants
import android.view.WindowManager
import android.view.Surface
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : NativeActivity() {

    companion object {
        init {
            // Already loaded by NativeActivity; loading it from Java as well binds the
            // `external` functions below.
            System.loadLibrary("rusty_map")
        }

        /** System bar heights in dp; the app pads its overlays (see `src/mobile.rs`). */
        @JvmStatic
        external fun nativeSetInsets(top: Float, bottom: Float, keyboard: Float)

        /** A new fix; `accuracy` < 0 and a NaN `bearing` or `speed` (m/s) mean unknown (see `src/location.rs`). */
        @JvmStatic
        external fun nativeSetLocation(lat: Double, lon: Double, accuracy: Float, bearing: Float, speed: Float)

        /** Location permission refused, or location turned off in the system settings. */
        @JvmStatic
        external fun nativeLocationUnavailable()

        /**
         * Where the top of the screen points, degrees clockwise from true north, and how far the
         * compass behind it is to be trusted (`SensorManager.SENSOR_STATUS_*`, see `src/location.rs`).
         */
        @JvmStatic
        external fun nativeSetHeading(degrees: Float, accuracy: Int)

        private const val NOTIFICATIONS_REQUEST_CODE = 1002

        /** At most one heading this often: plenty for a smoothly turning map. */
        private const val HEADING_INTERVAL_NS = 50_000_000L

        private const val LOCATION_REQUEST_CODE = 1001
        private const val UPDATE_INTERVAL_MS = 1000L
        /** A fix older than the last one by more than this is dropped. */
        private const val STALE_MS = 10_000L
    }

    /** Set by the app's location control; updates run only while this and the activity is resumed. */
    private var locationWanted = false
    private var listening = false
    private var lastFix: Location? = null

    private val locationManager by lazy { getSystemService(LocationManager::class.java) }

    private val locationListener = LocationListener { location -> onFix(location) }

    /** Guidance under way (`mobile::set_guidance`): location keeps coming in the background. */
    private var guiding = false
    /** The next instruction, while guiding: the service's notification shows it. */
    private var guidanceText = ""
    /** Recording a trip (`mobile::set_recording`): location keeps coming in the background too. */
    private var recording = false
    private var notificationsAsked = false
    private val toneGenerator by lazy {
        try {
            ToneGenerator(AudioManager.STREAM_NOTIFICATION, 60)
        } catch (e: RuntimeException) {
            null
        }
    }

    /** Called from Rust (`mobile::chime`) on any thread: a short, soft tone. */
    @Suppress("unused")
    fun chime() {
        toneGenerator?.startTone(ToneGenerator.TONE_PROP_ACK, 150)
    }

    /**
     * Called from Rust (`mobile::set_guidance`) on any thread: guidance starts (or its next
     * instruction, `text`, changes) — run as a foreground service so location keeps coming with
     * the app in the background — or ends.
     */
    @Suppress("unused")
    fun setGuidance(active: Boolean, text: String) {
        runOnUiThread {
            guiding = active
            guidanceText = text
            updateService()
        }
    }

    /**
     * Called from Rust (`mobile::set_recording`) on any thread: trip recording on or off. On, it
     * runs the same foreground service as guidance, so location keeps coming in the background.
     */
    @Suppress("unused")
    fun setRecording(active: Boolean) {
        runOnUiThread {
            recording = active
            if (active) {
                locationWanted = true
                startLocation()
            }
            updateService()
        }
    }

    /** The foreground service runs while guiding or recording; its notification says which. */
    private fun updateService() {
        val intent = Intent(this, NavigationService::class.java)
        if (!guiding && !recording) {
            stopService(intent)
            return
        }
        val (title, text) = if (guiding) {
            "Navigating" to guidanceText
        } else {
            "Recording a trip" to "Stop it from the map or in Settings."
        }
        // The notification needs the permission (Android 13+); guidance runs without it.
        if (Build.VERSION.SDK_INT >= 33 && !notificationsAsked &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            notificationsAsked = true
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), NOTIFICATIONS_REQUEST_CODE)
        }
        try {
            startForegroundService(
                intent.putExtra(NavigationService.EXTRA_TITLE, title)
                    .putExtra(NavigationService.EXTRA_TEXT, text)
            )
        } catch (e: RuntimeException) {
            // Not allowed from the background (Android 12+): guidance goes on in the foreground.
            android.util.Log.w("rusty_map", "navigation service: $e")
        }
    }

    /** Set while navigating (`location::set_heading_tracking`); the sensor runs only while this and the activity is resumed. */
    private var headingWanted = false
    private var headingListening = false
    private var lastHeadingNs = 0L
    private val sensorManager by lazy { getSystemService(SensorManager::class.java) }
    private val rotationMatrix = FloatArray(9)

    // The fused rotation vector (gyroscope, accelerometer and magnetometer): smooth and quick,
    // unlike GPS's course, which comes once a second and only when moving.
    private val headingListener = object : SensorEventListener {
        override fun onSensorChanged(event: SensorEvent) {
            if (event.timestamp - lastHeadingNs < HEADING_INTERVAL_NS) return
            lastHeadingNs = event.timestamp
            SensorManager.getRotationMatrixFromVector(rotationMatrix, event.values)
            val heading = screenHeading(rotationMatrix) ?: return
            // The rotation vector's own accuracy follows the magnetometer's calibration.
            nativeSetHeading(heading, event.accuracy)
        }

        override fun onAccuracyChanged(sensor: Sensor, accuracy: Int) {}
    }

    /**
     * Degrees from true north the phone faces, from its rotation matrix (device → east, north,
     * up): the screen's top edge while it lies flat, the back camera's way once it stands up (in a
     * car or bike mount), blended in between, where both point the same way. `null` when neither
     * points anywhere level.
     */
    private fun screenHeading(r: FloatArray): Float? {
        // The device axis towards the top of the screen as displayed.
        val (upX, upY) = when (display?.rotation) {
            Surface.ROTATION_90 -> -1f to 0f
            Surface.ROTATION_180 -> 0f to -1f
            Surface.ROTATION_270 -> 1f to 0f
            else -> 0f to 1f
        }
        // Level parts (east, north) of the screen-top axis plus the back's (-z).
        val east = r[0] * upX + r[1] * upY - r[2]
        val north = r[3] * upX + r[4] * upY - r[5]
        if (east * east + north * north < 0.01f) return null
        var degrees = Math.toDegrees(kotlin.math.atan2(east, north).toDouble()).toFloat()
        // Magnetic north to true north, once there's a fix to look the declination up at.
        lastFix?.let {
            degrees += GeomagneticField(
                it.latitude.toFloat(), it.longitude.toFloat(), it.altitude.toFloat(), System.currentTimeMillis()
            ).declination
        }
        return (degrees % 360f + 360f) % 360f
    }

    /** Called from Rust (`location::set_heading_tracking`) on any thread. */
    @Suppress("unused")
    fun setHeadingTracking(enabled: Boolean) {
        runOnUiThread {
            headingWanted = enabled
            if (enabled) startHeading() else stopHeading()
        }
    }

    private fun startHeading() {
        if (headingListening) return
        val sensor = sensorManager.getDefaultSensor(Sensor.TYPE_ROTATION_VECTOR) ?: return
        sensorManager.registerListener(headingListener, sensor, SensorManager.SENSOR_DELAY_GAME)
        headingListening = true
    }

    private fun stopHeading() {
        if (!headingListening) return
        sensorManager.unregisterListener(headingListener)
        headingListening = false
    }

    private fun findNativeSurfaceView(view: View): View? {
        if (view is SurfaceView) return view
        if (view is ViewGroup) {
            for (i in 0 until view.childCount) {
                val found = findNativeSurfaceView(view.getChildAt(i))
                if (found != null) return found
            }
        }
        return null
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Location already allowed, or not yet but turned on in the system settings: the position
        // shows from the start (`onResume` starts it, asking for the permission first if needed;
        // a refusal stops the asking until the next launch). With location turned off, nothing is
        // asked until the location control is tapped.
        locationWanted = hasLocationPermission() || locationManager.isLocationEnabled

        // Draw edge to edge on every version (enforced from API 35) with dark status bar icons
        // over the light map, and report the bars' sizes so the app pads itself.
        WindowCompat.setDecorFitsSystemWindows(window, false)
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = true
            isAppearanceLightNavigationBars = true
        }
        ViewCompat.setOnApplyWindowInsetsListener(window.decorView) { view, insets ->
            val density = resources.displayMetrics.density
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
            )
            // Edge to edge, the keyboard covers the window instead of shrinking it: its height
            // too, so the search sheet keeps its results above it.
            val keyboard = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
            nativeSetInsets(bars.top / density, bars.bottom / density, keyboard / density)
            ViewCompat.onApplyWindowInsets(view, insets)
        }

        window.decorView.post {
            findNativeSurfaceView(window.decorView)?.apply {
                isFocusable = true
                isFocusableInTouchMode = true
                requestFocus()
            }
        }
    }

    override fun onResume() {
        super.onResume()
        if (locationWanted) startLocation()
        if (headingWanted) startHeading()
    }

    override fun onPause() {
        super.onPause()
        // Guiding or recording, location goes on in the background (`NavigationService` keeps it
        // coming); the heading only turns the map on screen.
        if (!guiding && !recording) stopLocation()
        stopHeading()
    }

    /**
     * Called from Rust (`mobile::keep_screen_on`) on any thread, while guiding: the screen stays
     * on, and the app shows over the lock screen — locked with the power button, the next press
     * brings the directions back without unlocking (anything else still needs the phone
     * unlocked).
     */
    @Suppress("unused")
    fun setKeepScreenOn(on: Boolean) {
        runOnUiThread {
            if (on) {
                window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            } else {
                window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            }
            setShowWhenLocked(on)
        }
    }

    /** Called from Rust (`mobile::share`) on any thread: the system share sheet for `text`. */
    @Suppress("unused")
    fun share(subject: String, text: String) {
        runOnUiThread {
            val send = Intent(Intent.ACTION_SEND).apply {
                type = "text/plain"
                putExtra(Intent.EXTRA_SUBJECT, subject)
                putExtra(Intent.EXTRA_TEXT, text)
            }
            startActivity(Intent.createChooser(send, null))
        }
    }

    /**
     * Called from Rust (`mobile::share_file`) on any thread: the system share sheet for the file
     * at `path`, which must be under the cache's `shared/` folder (see `res/xml/shared_files.xml`).
     */
    @Suppress("unused")
    fun shareFile(path: String, mime: String, subject: String) {
        runOnUiThread {
            try {
                val uri = androidx.core.content.FileProvider.getUriForFile(
                    this, "$packageName.files", java.io.File(path)
                )
                val send = Intent(Intent.ACTION_SEND).apply {
                    type = mime
                    putExtra(Intent.EXTRA_STREAM, uri)
                    putExtra(Intent.EXTRA_SUBJECT, subject)
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
                startActivity(Intent.createChooser(send, subject))
            } catch (e: IllegalArgumentException) {
                System.err.println("rusty_map: can't share $path: $e")
            }
        }
    }

    /**
     * Called from Rust (`mobile::open_url`) on any thread: `url` in the app that handles it — the
     * browser, the dialer (`tel:`, prefilled, not called) or the mail app (`mailto:`).
     */
    @Suppress("unused")
    fun openUrl(url: String) {
        runOnUiThread {
            val action = if (url.startsWith("tel:")) Intent.ACTION_DIAL else Intent.ACTION_VIEW
            try {
                startActivity(Intent(action, Uri.parse(url)))
            } catch (e: ActivityNotFoundException) {
                System.err.println("rusty_map: no app opens $url")
            }
        }
    }

    /** Called from Rust (`mobile::haptic`) on any thread; `kind` is `mobile::Haptic`. */
    @Suppress("unused")
    fun haptic(kind: Int) {
        val constant = when (kind) {
            1 -> HapticFeedbackConstants.TOGGLE_ON
            2 -> HapticFeedbackConstants.CONFIRM
            else -> HapticFeedbackConstants.VIRTUAL_KEY
        }
        runOnUiThread { window.decorView.performHapticFeedback(constant) }
    }

    /** Called from Rust (`location::set_tracking`) on any thread. */
    @Suppress("unused")
    fun setLocationTracking(enabled: Boolean) {
        runOnUiThread {
            locationWanted = enabled
            if (enabled) startLocation() else stopLocation()
        }
    }

    private fun hasLocationPermission(): Boolean =
        checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED ||
            checkSelfPermission(Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED

    @SuppressLint("MissingPermission")
    private fun startLocation() {
        if (listening) return
        if (!hasLocationPermission()) {
            requestPermissions(
                arrayOf(Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION),
                LOCATION_REQUEST_CODE
            )
            return
        }
        val manager = locationManager
        if (!manager.isLocationEnabled) {
            locationWanted = false
            nativeLocationUnavailable()
            return
        }
        val providers = if (manager.hasProvider(LocationManager.FUSED_PROVIDER)) {
            listOf(LocationManager.FUSED_PROVIDER)
        } else {
            listOf(LocationManager.GPS_PROVIDER, LocationManager.NETWORK_PROVIDER)
                .filter { manager.isProviderEnabled(it) }
        }
        if (providers.isEmpty()) {
            locationWanted = false
            nativeLocationUnavailable()
            return
        }
        val request = LocationRequest.Builder(UPDATE_INTERVAL_MS)
            .setQuality(LocationRequest.QUALITY_HIGH_ACCURACY)
            .setMinUpdateIntervalMillis(UPDATE_INTERVAL_MS / 2)
            .build()
        // The last known fix first, so the dot shows before the first fresh one.
        providers.mapNotNull { manager.getLastKnownLocation(it) }
            .maxByOrNull { it.elapsedRealtimeNanos }
            ?.let { onFix(it) }
        for (provider in providers) {
            manager.requestLocationUpdates(provider, request, mainExecutor, locationListener)
        }
        listening = true
    }

    private fun stopLocation() {
        if (!listening) return
        locationManager.removeUpdates(locationListener)
        listening = false
    }

    // Several providers may feed the listener (GPS and network without the fused one): keep a
    // fix unless it is older than the last one or clearly worse while the last is still fresh.
    private fun onFix(location: Location) {
        val last = lastFix
        if (last != null) {
            val ageDifferenceMs = (location.elapsedRealtimeNanos - last.elapsedRealtimeNanos) / 1_000_000
            if (ageDifferenceMs < 0) return
            val worse = location.hasAccuracy() && last.hasAccuracy() &&
                location.accuracy > last.accuracy * 2 && location.accuracy > 50f
            if (worse && ageDifferenceMs < STALE_MS) return
        }
        lastFix = location
        val bearing = if (location.hasBearing() && location.hasSpeed() && location.speed > 0.5f) {
            location.bearing
        } else {
            Float.NaN
        }
        nativeSetLocation(
            location.latitude,
            location.longitude,
            if (location.hasAccuracy()) location.accuracy else -1f,
            bearing,
            if (location.hasSpeed()) location.speed else Float.NaN
        )
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != LOCATION_REQUEST_CODE) return
        if (grantResults.any { it == PackageManager.PERMISSION_GRANTED }) {
            if (locationWanted) startLocation()
        } else {
            locationWanted = false
            nativeLocationUnavailable()
        }
    }

    // Back is handled in native code (Freya `on_global_key_down`, `NamedKey::BrowserBack`):
    // suppressing the default keeps the activity from finishing before it gets the key.
    @SuppressLint("GestureBackNavigation")
    @Deprecated("Deprecated in Java")
    override fun onBackPressed() {
    }

    override fun onDestroy() {
        super.onDestroy()
        // winit allows one event loop per process: the next launch must be a fresh process.
        if (isFinishing) android.os.Process.killProcess(android.os.Process.myPid())
    }
}
