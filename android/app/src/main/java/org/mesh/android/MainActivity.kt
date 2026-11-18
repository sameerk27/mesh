package org.mesh.android

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import org.mesh.android.ui.MeshNav
import org.mesh.android.ui.theme.MeshTheme

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val repo = (application as MeshApp).repo
        setContent {
            MeshTheme {
                MeshNav(repo)
            }
        }
    }
}
