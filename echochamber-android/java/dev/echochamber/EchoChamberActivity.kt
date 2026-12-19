package dev.echochamber

import android.os.Bundle
import dev.rune.RuneActivity

/** Hosts the Rune view and publishes the application context before Rune starts the app. */
class EchoChamberActivity : RuneActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        AndroidHost.install(applicationContext)
        super.onCreate(savedInstanceState)
    }
}
