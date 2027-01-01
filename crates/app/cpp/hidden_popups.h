#pragma once

// Ends the enter and the exit transition of each popup in a window that hides, and of one that
// opens or closes while its window is hidden. Call after the QGuiApplication exists.
void hyperbox_app_end_hidden_popups();
