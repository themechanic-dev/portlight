#include "pl_files.h"

#include <cstring>

namespace {

struct Files {
  GtkWindow* window = nullptr;
  FlMethodChannel* channel = nullptr;
  // A drag is over the window (Dart shows where the files would go).
  bool over = false;
};

Files& files() {
  static Files f;
  return f;
}

const char kUriList[] = "text/uri-list";

// The user's own home: inside a snap (the Snap Store's Portlight) HOME is the snap's, SNAP_REAL_HOME the user's.
const gchar* user_home() {
  const gchar* real = g_getenv("SNAP_REAL_HOME");
  return real != nullptr && *real != '\0' && g_getenv("SNAP") != nullptr ? real : g_get_home_dir();
}

void tell(const char* method, FlValue* args) {
  if (files().channel == nullptr) return;
  fl_method_channel_invoke_method(files().channel, method, args, nullptr, nullptr, nullptr);
}

void leave() {
  if (!files().over) return;
  files().over = false;
  tell("dragLeave", nullptr);
}

gboolean on_motion(GtkWidget* widget, GdkDragContext* context, gint, gint, guint time, gpointer) {
  // Only files (a list of URIs): text or a picture dragged from a page is not for here.
  if (gtk_drag_dest_find_target(widget, context, nullptr) == GDK_NONE) {
    gdk_drag_status(context, static_cast<GdkDragAction>(0), time);
    return FALSE;
  }
  gdk_drag_status(context, GDK_ACTION_COPY, time);
  if (!files().over) {
    files().over = true;
    tell("dragEnter", nullptr);
  }
  return TRUE;
}

void on_leave(GtkWidget*, GdkDragContext*, guint, gpointer) { leave(); }

gboolean on_drop(GtkWidget* widget, GdkDragContext* context, gint, gint, guint time, gpointer) {
  GdkAtom target = gtk_drag_dest_find_target(widget, context, nullptr);
  if (target == GDK_NONE) return FALSE;
  gtk_drag_get_data(widget, context, target, time);
  return TRUE;
}

void on_data(GtkWidget*, GdkDragContext* context, gint, gint, GtkSelectionData* data, guint, guint time, gpointer) {
  leave();
  g_autoptr(FlValue) paths = fl_value_new_list();
  gchar** uris = data != nullptr ? gtk_selection_data_get_uris(data) : nullptr;
  for (gchar** u = uris; u != nullptr && *u != nullptr; u++) {
    // Files of this computer only (a browser may drop an http link).
    g_autofree gchar* path = g_filename_from_uri(*u, nullptr, nullptr);
    if (path != nullptr) fl_value_append_take(paths, fl_value_new_string(path));
  }
  g_strfreev(uris);
  const bool any = fl_value_get_length(paths) > 0;
  gtk_drag_finish(context, any, FALSE, time);
  if (any) tell("drop", paths);
}

void picked(GtkNativeDialog* dialog, gint response, gpointer user) {
  FlMethodCall* call = FL_METHOD_CALL(user);
  g_autoptr(FlValue) paths = fl_value_new_list();
  if (response == GTK_RESPONSE_ACCEPT) {
    GSList* chosen = gtk_file_chooser_get_filenames(GTK_FILE_CHOOSER(dialog));
    for (GSList* f = chosen; f != nullptr; f = f->next) {
      fl_value_append_take(paths, fl_value_new_string(static_cast<const gchar*>(f->data)));
    }
    g_slist_free_full(chosen, g_free);
  }
  fl_method_call_respond_success(call, paths, nullptr);
  g_object_unref(call);
  g_object_unref(dialog);
}

const gchar* string_arg(FlMethodCall* call, const char* key) {
  FlValue* args = fl_method_call_get_args(call);
  if (args == nullptr || fl_value_get_type(args) != FL_VALUE_TYPE_MAP) return nullptr;
  FlValue* v = fl_value_lookup_string(args, key);
  return v != nullptr && fl_value_get_type(v) == FL_VALUE_TYPE_STRING ? fl_value_get_string(v) : nullptr;
}

// The file manager could not select it (none that speaks FileManager1): its folder opens instead.
void shown(GObject* bus, GAsyncResult* result, gpointer user) {
  g_autofree gchar* uri = static_cast<gchar*>(user);
  g_autoptr(GError) error = nullptr;
  g_autoptr(GVariant) answer = g_dbus_connection_call_finish(G_DBUS_CONNECTION(bus), result, &error);
  if (answer != nullptr) return;
  g_autoptr(GFile) file = g_file_new_for_uri(uri);
  g_autoptr(GFile) parent = g_file_get_parent(file);
  if (parent == nullptr) return;
  g_autofree gchar* folder = g_file_get_uri(parent);
  g_app_info_launch_default_for_uri(folder, nullptr, nullptr);
}

void show(const gchar* path) {
  g_autofree gchar* uri = g_filename_to_uri(path, nullptr, nullptr);
  if (uri == nullptr) return;
  g_autoptr(GDBusConnection) bus = g_bus_get_sync(G_BUS_TYPE_SESSION, nullptr, nullptr);
  if (bus == nullptr) return;
  const gchar* items[] = {uri, nullptr};
  g_dbus_connection_call(bus, "org.freedesktop.FileManager1", "/org/freedesktop/FileManager1",
                         "org.freedesktop.FileManager1", "ShowItems", g_variant_new("(^ass)", items, ""), nullptr,
                         G_DBUS_CALL_FLAGS_NONE, 5000, nullptr, shown, g_strdup(uri));
}

}  // namespace

void pl_files_attach(GtkWindow* window, FlMethodChannel* channel) {
  files().window = window;
  files().channel = channel;
  if (window == nullptr) return;
  static GtkTargetEntry targets[] = {{const_cast<gchar*>(kUriList), 0, 0}};
  // No GTK_DEST_DEFAULT_*: the window says itself what it takes, and when (Dart shows it).
  gtk_drag_dest_set(GTK_WIDGET(window), static_cast<GtkDestDefaults>(0), targets, 1, GDK_ACTION_COPY);
  g_signal_connect(window, "drag-motion", G_CALLBACK(on_motion), nullptr);
  g_signal_connect(window, "drag-leave", G_CALLBACK(on_leave), nullptr);
  g_signal_connect(window, "drag-drop", G_CALLBACK(on_drop), nullptr);
  g_signal_connect(window, "drag-data-received", G_CALLBACK(on_data), nullptr);
}

bool pl_files_on_call(FlMethodCall* call) {
  const gchar* method = fl_method_call_get_name(call);
  if (strcmp(method, "pickFiles") == 0) {
    GtkFileChooserNative* dialog = gtk_file_chooser_native_new("Send files", files().window,
                                                               GTK_FILE_CHOOSER_ACTION_OPEN, "_Send", "_Cancel");
    gtk_file_chooser_set_select_multiple(GTK_FILE_CHOOSER(dialog), TRUE);
    gtk_native_dialog_set_modal(GTK_NATIVE_DIALOG(dialog), TRUE);
    g_signal_connect(dialog, "response", G_CALLBACK(picked), g_object_ref(call));
    gtk_native_dialog_show(GTK_NATIVE_DIALOG(dialog));
    return true;
  }
  if (strcmp(method, "downloads") == 0) {
    const gchar* dir = g_get_user_special_dir(G_USER_DIRECTORY_DOWNLOAD);
    g_autofree gchar* fallback = g_build_filename(user_home(), "Downloads", nullptr);
    g_autoptr(FlValue) path = fl_value_new_string(dir != nullptr ? dir : fallback);
    fl_method_call_respond_success(call, path, nullptr);
    return true;
  }
  // The user's Videos folder: recordings go into Portlight in it (M14).
  if (strcmp(method, "videos") == 0) {
    const gchar* dir = g_get_user_special_dir(G_USER_DIRECTORY_VIDEOS);
    g_autofree gchar* fallback = g_build_filename(user_home(), "Videos", nullptr);
    g_autoptr(FlValue) path = fl_value_new_string(dir != nullptr ? dir : fallback);
    fl_method_call_respond_success(call, path, nullptr);
    return true;
  }
  if (strcmp(method, "showFile") == 0) {
    const gchar* path = string_arg(call, "path");
    if (path != nullptr) show(path);
    fl_method_call_respond_success(call, nullptr, nullptr);
    return true;
  }
  return false;
}
