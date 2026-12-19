package dev.echochamber

import android.os.Bundle
import dev.rune.RuneActivity

/** Hosts the Rune view and publishes the application context before Rune starts the app. */
class EchoChamberActivity : RuneActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        AndroidHost.install(applicationContext)
        super.onCreate(savedInstanceState)
        AndroidHost.attachActivity(this)
    }

    override fun onResume() {
        super.onResume()
        AndroidHost.onResume()
    }

    override fun onPause() {
        AndroidHost.onPause()
        super.onPause()
    }

    override fun onDestroy() {
        AndroidHost.detachActivity(this)
        super.onDestroy()
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        if (!AndroidHost.onRequestPermissionsResult(requestCode, grantResults)) {
            super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        }
    }
}
