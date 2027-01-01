/* Ask the user for a file like a program in a sandbox, and print what is in it.
 *
 * desktop.py makes a Flatpak app of this. It speaks D-Bus itself, so that the app needs no
 * libraries, and keeps its connection open, because the dialog closes with it.
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static unsigned char message[1024];
static size_t length;

static void fail(const char *text) {
  printf("error: %s\n", text);
  exit(1);
}

static void align(size_t size) {
  while (length % size) message[length++] = 0;
}

static void number(uint32_t value) {
  align(4);
  memcpy(message + length, &value, 4);
  length += 4;
}

static void string(const char *text) {
  number(strlen(text));
  strcpy((char *)message + length, text);
  length += strlen(text) + 1;
}

/* One field of the header. `type` is "s" for a string and "o" for a path. */
static void field(unsigned char code, const char *type, const char *value) {
  align(8);
  message[length++] = code;
  message[length++] = 1;
  message[length++] = type[0];
  message[length++] = 0;
  string(value);
}

static void call(int bus, uint32_t serial, const char *destination, const char *path,
                 const char *interface, const char *member, const char *title) {
  length = 0;
  memcpy(message, "l\1\0\1", 4); /* little endian, a call, no flags, version 1 */
  length = 4;
  number(0); /* the size of the body */
  number(serial);
  number(0); /* the size of the fields */
  size_t start = length;
  field(1, "o", path);
  field(2, "s", interface);
  field(3, "s", member);
  field(6, "s", destination);
  if (title) {
    align(8);
    memcpy(message + length, "\10\1g\0\7ssa{sv}", 13);
    length += 13;
  }
  uint32_t size = length - start;
  memcpy(message + 12, &size, 4);
  align(8);
  start = length;
  if (title) {
    string(""); /* the window that asks */
    string(title);
    number(0); /* no options */
    align(8);
  }
  size = length - start;
  memcpy(message + 4, &size, 4);
  if (write(bus, message, length) != (ssize_t)length) fail("cannot write to the bus");
}

int main(void) {
  static char buffer[65536];
  const char *address = getenv("DBUS_SESSION_BUS_ADDRESS");
  const char *path = address ? strstr(address, "path=") : NULL;
  struct sockaddr_un name = {.sun_family = AF_UNIX};
  if (!path) fail("no address of the bus");
  path += 5;
  if (strcspn(path, ",;") >= sizeof name.sun_path) fail("the address is too long");
  memcpy(name.sun_path, path, strcspn(path, ",;"));
  int bus = socket(AF_UNIX, SOCK_STREAM, 0);
  if (connect(bus, (struct sockaddr *)&name, sizeof name)) fail("cannot connect to the bus");

  char user[16], hex[40] = "";
  snprintf(user, sizeof user, "%d", getuid());
  for (size_t i = 0; user[i]; i++) sprintf(hex + 2 * i, "%02x", user[i]);
  if (write(bus, "", 1) != 1) fail("cannot write to the bus");
  dprintf(bus, "AUTH EXTERNAL %s\r\n", hex);
  if (read(bus, buffer, sizeof buffer) < 2 || memcmp(buffer, "OK", 2)) fail("not accepted");
  dprintf(bus, "BEGIN\r\n");

  call(bus, 1, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello",
       NULL);
  call(bus, 2, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop",
       "org.freedesktop.portal.FileChooser", "OpenFile", "Choose a file");

  size_t have = 0;
  for (;;) {
    ssize_t count = read(bus, buffer + have, sizeof buffer - 1 - have);
    if (count <= 0) fail("the bus has closed the connection");
    have += count;
    char *found = memmem(buffer, have, "file://", 7);
    if (found && memchr(found, 0, buffer + have - found)) {
      char *file = found + 7;
      FILE *stream = fopen(file, "r");
      if (!stream) fail("cannot open the file");
      char text[256] = "";
      if (!fgets(text, sizeof text, stream)) fail("the file is empty");
      printf("%s: %s", file, text);
      return 0;
    }
    if (memmem(buffer, have, "org.freedesktop.DBus.Error", 26)) fail("the portal refuses");
  }
}
