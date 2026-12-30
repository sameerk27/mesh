package org.mesh.android.core

/** A web address in a message: characters [start] until [end], opened as [url]. */
internal data class Link(val start: Int, val end: Int, val url: String)

// No invisible characters: they could make an address read as another one.
private val LINK = Regex("""\b(?:https?://|www\.)[^\s<>"\p{Cc}\p{Cf}]+""", RegexOption.IGNORE_CASE)
private const val AFTER_LINK = ".,;:!?'*…’”»"

/**
 * The web addresses in [text]: those written with http(s):// or www., so
 * nothing else in a sentence turns into a link by surprise. Punctuation after
 * an address isn't part of it, nor is a bracket it doesn't open.
 */
internal fun findLinks(text: String): List<Link> = LINK.findAll(text).mapNotNull { m ->
    val v = m.value
    var round = v.count { it == ')' } - v.count { it == '(' }
    var square = v.count { it == ']' } - v.count { it == '[' }
    var n = v.length
    while (n > 0) {
        when (v[n - 1]) {
            in AFTER_LINK -> {}
            ')' -> if (round-- <= 0) break
            ']' -> if (square-- <= 0) break
            else -> break
        }
        n--
    }
    val shown = v.substring(0, n)
    val scheme = shown.substringBefore("://", "").lowercase()
    val rest = if (scheme.isEmpty()) shown else shown.substring(scheme.length + 3)
    val host = rest.takeWhile { it !in "/?#" }
    when {
        host.none { it.isLetterOrDigit() } -> null
        scheme.isEmpty() && host.count { it == '.' } < 2 -> null // "www." and one word
        else -> Link(m.range.first, m.range.first + n, "${scheme.ifEmpty { "https" }}://$rest")
    }
}.toList()
