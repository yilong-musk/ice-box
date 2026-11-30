// SPDX-License-Identifier: GPL-3.0-or-later

package com.yilongmusk.icebox.tunnel

import android.content.Context
import java.io.File

/**
 * Remove leftover `*.srs` files from `filesDir/geoip`.
 *
 * The app used to extract shipped rule-sets there. The host and the `:tunnel`
 * process share the directory. Call this before the runtime writes
 * `config.json`. Downloaded rule-sets live elsewhere and are not touched.
 * A missing directory is left alone.
 */
fun removeShippedRuleSets(context: Context) {
    val target = File(context.filesDir, "geoip")
    if (!target.isDirectory) return
    target.listFiles()?.forEach { file ->
        if (file.isFile && file.name.endsWith(".srs")) {
            file.delete()
        }
    }
}
