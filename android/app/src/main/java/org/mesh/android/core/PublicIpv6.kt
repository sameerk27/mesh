package org.mesh.android.core

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import java.net.Inet6Address

/**
 * Whether the network this phone is on gives it a public IPv6 address, the
 * one way a phone node is reachable without a relay (§7.6.3, step 1).
 *
 * Having the address isn't proof that others can connect in: home routers
 * often firewall inbound IPv6. The node's own reachability check (AutoNAT)
 * settles that once it runs. Mobile networks that hand out public IPv6
 * (Jio, for one) have been seen to let inbound TCP and UDP through.
 */
object PublicIpv6 {
    enum class Link { WIFI, MOBILE, OTHER, NONE }

    data class State(val link: Link, val publicV6: Boolean)

    fun current(context: Context): State {
        val cm = context.getSystemService(ConnectivityManager::class.java) ?: return State(Link.NONE, false)
        val net = cm.activeNetwork ?: return State(Link.NONE, false)
        val caps = cm.getNetworkCapabilities(net)
        val link = when {
            caps == null -> Link.OTHER
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) || caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> Link.WIFI
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> Link.MOBILE
            else -> Link.OTHER
        }
        val v6 = cm.getLinkProperties(net)?.linkAddresses.orEmpty().any { isGlobal(it.address) }
        return State(link, v6)
    }

    /** Global unicast (2000::/3): not link-local, unique-local, loopback or the like. */
    private fun isGlobal(a: java.net.InetAddress): Boolean =
        a is Inet6Address && (a.address[0].toInt() and 0xe0) == 0x20
}
