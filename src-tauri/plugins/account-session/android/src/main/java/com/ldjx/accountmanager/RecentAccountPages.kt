package com.ldjx.accountmanager

import android.app.ActivityManager
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.MutableContextWrapper
import android.content.res.Configuration
import android.graphics.Bitmap
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.ViewGroup
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.webkit.WebViewCompat

internal object RecentAccountPages : ComponentCallbacks2 {
    // Keep the last few account pages warm so switching back is instant
    // instead of a cold WebView + full page reload. Memory pressure still
    // evicts everything via onTrimMemory/onLowMemory and canRetain().
    private const val MAX_ACCOUNT_PAGES = 3
    private const val IDLE_TIMEOUT_MS = 300_000L
    private data class Entry(val view: WebView, val expiresAt: Long, val proxyUrl: String?)

    private val pages = linkedMapOf<Pair<String, String>, Entry>()
    private val handler = Handler(Looper.getMainLooper())
    private val expire = Runnable { trim(MAX_ACCOUNT_PAGES) }
    private var memoryManager: ActivityManager? = null

    private val parkedClient = object : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) =
            request.isForMainFrame

        override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) = discardView(view)

        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            discardView(view)
            return true
        }
    }

    private fun canRetain(context: Context): Boolean {
        val app = context.applicationContext
        val manager = memoryManager ?: app.getSystemService(ActivityManager::class.java).also {
            memoryManager = it
            app.registerComponentCallbacks(this)
        }
        return !manager.isLowRamDevice && !ActivityManager.MemoryInfo().also(manager::getMemoryInfo).lowMemory
    }

    private fun isReusable(view: WebView, spec: AndroidAccountSessionSpec): Boolean {
        val uri = view.url?.let(Uri::parse) ?: return false
        val entryHost = Uri.parse(spec.entryUrl).host ?: return false
        return AccountSessionCoordinator.hostMatchesAllowed(uri, listOf(entryHost)) &&
            AccountSessionCoordinator.hostMatchesAllowed(uri, spec.allowedHosts) &&
            runCatching { WebViewCompat.getProfile(view).name == spec.uuid }.getOrDefault(false)
    }

    fun take(context: Context, spec: AndroidAccountSessionSpec): WebView? {
        if (!canRetain(context)) {
            trim(0)
            return null
        }
        trim(MAX_ACCOUNT_PAGES)
        val entry = pages.remove(spec.providerId to spec.uuid)
        trim(MAX_ACCOUNT_PAGES - 1)
        if (entry == null) return null
        val view = entry.view
        // Proxy override is process-wide: only reuse a parked page when it
        // was parked under the exact same proxy, never across proxies.
        if (spec.isColdStart || entry.proxyUrl != spec.proxyUrl || !isReusable(view, spec)) {
            runCatching { view.destroy() }
            return null
        }
        return view
    }

    fun park(view: WebView, spec: AndroidAccountSessionSpec) {
        val wrapper = view.context as? MutableContextWrapper
        if (wrapper == null || !canRetain(view.context) || !isReusable(view, spec)) {
            runCatching { (view.parent as? ViewGroup)?.removeView(view) }
            runCatching { view.stopLoading() }
            runCatching { view.destroy() }
            return
        }
        if (view.parent != null) {
            runCatching { (view.parent as? ViewGroup)?.removeView(view) }
            if (view.parent != null) {
                runCatching { view.stopLoading() }
                runCatching { view.destroy() }
                return
            }
        }
        runCatching { view.stopLoading() }
        view.webViewClient = parkedClient
        runCatching { view.onPause() }
        wrapper.baseContext = wrapper.applicationContext
        val key = spec.providerId to spec.uuid
        pages.remove(key)?.view?.let { old -> runCatching { old.destroy() } }
        pages[key] = Entry(view, SystemClock.elapsedRealtime() + IDLE_TIMEOUT_MS, spec.proxyUrl)
        trim(MAX_ACCOUNT_PAGES)
    }

    fun discardProfile(uuid: String) {
        pages.keys.filter { it.second == uuid }.forEach {
            pages.remove(it)?.view?.let { v -> runCatching { v.destroy() } }
        }
    }

    fun discardAll() = trim(0)

    private fun discardView(view: WebView) {
        val key = pages.entries.firstOrNull { it.value.view === view }?.key ?: return
        pages.remove(key)
        runCatching { view.destroy() }
    }

    private fun trim(limit: Int) {
        handler.removeCallbacks(expire)
        while (pages.isNotEmpty()) {
            val first = pages.entries.first()
            val remaining = first.value.expiresAt - SystemClock.elapsedRealtime()
            if (pages.size <= limit && remaining > 0) {
                handler.postDelayed(expire, remaining)
                return
            }
            pages.remove(first.key)
            runCatching { first.value.view.destroy() }
        }
    }

    override fun onTrimMemory(level: Int) {
        if (level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_MODERATE) trim(0)
    }

    override fun onLowMemory() = trim(0)
    override fun onConfigurationChanged(newConfig: Configuration) = trim(0)
}
