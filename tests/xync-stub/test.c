// Runs the EFI stub on the build host with a simulated firmware, see run.sh.
//
// Checks that it starts a correct image, refuses broken ones and cleans up after
// itself. Then it makes random changes to the headers: the address sanitizer stops the
// test if the stub reads or writes outside of the image.

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>

#define STUB_TEST
#include "../../recipes/core/xync-boot/stub.c"

#define CHECK(condition) \
  do { \
    if (!(condition)) { \
      printf("FAIL: %s, line %d: %s\n", current, __LINE__, #condition); \
      exit(1); \
    } \
  } while (0)

// The kernel is a small PE file with a code and a data section.
enum { KERNEL_FILE = 0x600, KERNEL_IMAGE = 0x3000, SELF_SIZE = 0x6000 };
enum { AT_LINUX = 0x1000, AT_INITRD = 0x3000, AT_CMDLINE = 0x4000 };

static const char *current;
static struct loaded_image loaded;
static struct system_table table;
static struct boot_services services;
static struct text_output output;
static struct memory_attributes attributes;
static int started, protocols, pools, protections;
static u8 *pages;
static u64 page_count;

static EFIAPI efi_status print(struct text_output *this, const u16 *text) {
  (void)this, (void)text;
  return 0;
}

static EFIAPI efi_status stall(u64 microseconds) {
  (void)microseconds;
  return 0;
}

static EFIAPI efi_status handle_protocol(efi_handle handle, const struct guid *guid, void **found) {
  (void)handle, (void)guid;
  *found = &loaded;
  return 0;
}

static EFIAPI efi_status locate_protocol(const struct guid *guid, void *key, void **found) {
  (void)guid, (void)key;
  *found = &attributes;
  return 0;
}

static EFIAPI efi_status change_attributes(struct memory_attributes *this, u64 base, u64 size,
                                           u64 flags) {
  (void)this, (void)flags;
  CHECK(base % PAGE_SIZE == 0 && size % PAGE_SIZE == 0 && size);
  CHECK(base >= (u64)pages && base + size <= (u64)pages + page_count * PAGE_SIZE);
  protections++;
  return 0;
}

// Memory from malloc() is not executable, so do what the stub asks for.
static EFIAPI efi_status clear_attributes(struct memory_attributes *this, u64 base, u64 size,
                                          u64 flags) {
  if (flags & EFI_MEMORY_XP) CHECK(!mprotect((void *)base, size, PROT_READ | PROT_EXEC));
  return change_attributes(this, base, size, flags);
}

static void release_pages(void) {
  if (!pages) return;
  mprotect(pages, page_count * PAGE_SIZE, PROT_READ | PROT_WRITE);
  free(pages);
  pages = 0;
}

static EFIAPI efi_status allocate_pages(u32 type, u32 memory, u64 count, u64 *address) {
  (void)type, (void)memory;
  CHECK(!pages);
  if (!count || count > 64) return EFI_ERROR(9);
  pages = aligned_alloc(PAGE_SIZE, count * PAGE_SIZE);
  page_count = count;
  *address = (u64)pages;
  return 0;
}

static EFIAPI efi_status free_pages(u64 address, u64 count) {
  CHECK(address == (u64)pages && count == page_count);
  release_pages();
  return 0;
}

static EFIAPI efi_status allocate_pool(u32 memory, u64 size, void **buffer) {
  (void)memory;
  *buffer = malloc(size);
  pools++;
  return 0;
}

static EFIAPI efi_status free_pool(void *buffer) {
  free(buffer);
  pools--;
  return 0;
}

static EFIAPI efi_status install(efi_handle *handle, ...) {
  *handle = &protocols;
  protocols++;
  return 0;
}

static EFIAPI efi_status uninstall(efi_handle handle, ...) {
  CHECK(handle == &protocols);
  protocols--;
  return 0;
}

// Stands in for the kernel, which looks at what the stub prepared.
static EFIAPI efi_status kernel_entry(efi_handle handle, struct system_table *system) {
  (void)handle;
  CHECK(system == &table);
  CHECK(loaded.image_base == pages && loaded.image_size == KERNEL_IMAGE);
  CHECK(loaded.load_options_size == 10 && !memcmp(loaded.load_options, L"ro x", 10));
  CHECK(protocols == 1);
  u8 buffer[4];
  u64 size = 0;
  CHECK(initrd_loader.load_file(&initrd_loader, 0, 0, &size, 0) == EFI_BUFFER_TOO_SMALL);
  CHECK(size == 4);
  CHECK(!initrd_loader.load_file(&initrd_loader, 0, 0, &size, buffer));
  CHECK(!memcmp(buffer, "cpio", 4));
  started++;
  return EFI_UNSUPPORTED;
}

static struct pe_section *add_section(u8 *image, const char *name, u32 address, u32 size,
                                      u32 raw, u32 raw_size, u32 flags) {
  struct pe_header *pe = (struct pe_header *)(image + 0x40);
  struct pe_section *section = &sections(pe)[pe->section_count++];
  memcpy(section->name, name, strnlen(name, 8));
  section->virtual_address = address;
  section->virtual_size = size;
  section->raw_offset = raw;
  section->raw_size = raw_size;
  section->characteristics = flags;
  return section;
}

static void add_header(u8 *image, u32 image_size) {
  image[0] = 'M', image[1] = 'Z';
  *(u32 *)(image + 0x3c) = 0x40;
  struct pe_header *pe = (struct pe_header *)(image + 0x40);
  pe->signature = PE_SIGNATURE;
  pe->machine = PE_MACHINE_X86_64;
  pe->magic = PE_MAGIC_64;
  pe->optional_header_size = 240;
  pe->headers_size = 0x400;
  pe->image_size = image_size;
}

// Make a stub image in memory, with a kernel in it. It is exactly as long as it claims
// to be, so that reading past its end is noticed.
static u8 *make_image(void) {
  u8 *self = aligned_alloc(PAGE_SIZE, SELF_SIZE);
  memset(self, 0, SELF_SIZE);
  add_header(self, SELF_SIZE);
  add_section(self, ".linux", AT_LINUX, KERNEL_FILE, 0, 0, 0);
  add_section(self, ".initrd", AT_INITRD, 4, 0, 0, 0);
  add_section(self, ".cmdline", AT_CMDLINE, 6, 0, 0, 0);
  memcpy(self + AT_INITRD, "cpio", 4);
  memcpy(self + AT_CMDLINE, "ro x\0", 6);

  u8 *kernel = self + AT_LINUX;
  add_header(kernel, KERNEL_IMAGE);
  ((struct pe_header *)(kernel + 0x40))->entry = 0x1010;
  add_section(kernel, ".text", 0x1000, 0x100, 0x400, 0x100, PE_SECTION_EXECUTE);
  add_section(kernel, ".data", 0x2000, 0x800, 0x500, 0x100, 0);
  memset(kernel + 0x400, 0xaa, 0x100);
  memset(kernel + 0x500, 0xbb, 0x100);
  return self;
}

static void reset(u8 *self) {
  started = protocols = pools = protections = 0;
  release_pages();
  memset(&loaded, 0, sizeof(loaded));
  loaded.image_base = self;
  loaded.image_size = SELF_SIZE;
}

// What a broken image must never do is start, or leave something behind.
static void refuses(const char *name, u8 *self) {
  current = name;
  reset(self);
  CHECK(efi_main(0, &table) == EFI_LOAD_ERROR);
  CHECK(!protocols && !pools && !pages);
  CHECK(loaded.image_base == self && !loaded.load_options);
  free(self);
  printf("PASS: refuses %s\n", name);
}

// efi_main() jumps to the kernel's entry point, so a correct image needs real code there:
// a jump to kernel_entry().
static void put_code(u8 *self) {
  u8 *code = self + AT_LINUX + 0x410;
  code[0] = 0x48, code[1] = 0xb8;
  void *target = (void *)kernel_entry;
  memcpy(code + 2, &target, 8);
  code[10] = 0xff, code[11] = 0xe0;
}

int main(int count, char **arguments) {
  output.output_string = print;
  attributes.set = change_attributes;
  attributes.clear = clear_attributes;
  services = (struct boot_services){
      .allocate_pages = allocate_pages,
      .free_pages = free_pages,
      .allocate_pool = allocate_pool,
      .free_pool = free_pool,
      .handle_protocol = handle_protocol,
      .stall = stall,
      .locate_protocol = locate_protocol,
      .install_multiple_protocol_interfaces = install,
      .uninstall_multiple_protocol_interfaces = uninstall,
  };
  table.console_out = &output;
  table.boot_services = &services;

  u8 *self;
#define KERNEL ((struct pe_header *)(self + AT_LINUX + 0x40))
#define SELF ((struct pe_header *)(self + 0x40))
#define REFUSES(name, change) \
  do { \
    self = make_image(); \
    change; \
    refuses(name, self); \
  } while (0)

  REFUSES("a kernel that is no PE file", self[AT_LINUX] = 0);
  REFUSES("a PE header outside of the file", *(u32 *)(self + AT_LINUX + 0x3c) = 0xfffffffc);
  REFUSES("a kernel for another processor", KERNEL->machine = 0xaa64);
  REFUSES("too many sections", KERNEL->section_count = 0xffff);
  REFUSES("a section past the end of the file", sections(KERNEL)[1].raw_offset = 0xffffff00);
  REFUSES("a section past the end of the image", sections(KERNEL)[1].virtual_size = 0xffffffff);
  REFUSES("overlapping sections", sections(KERNEL)[1].virtual_address = 0x1080);
  REFUSES("a section over the headers", sections(KERNEL)[0].virtual_address = 0x100);
  REFUSES("headers longer than the file", KERNEL->headers_size = 0x10000);
  REFUSES("an entry point outside of the image", KERNEL->entry = 0xfffffff0);
  REFUSES("an entry point in data", KERNEL->entry = 0x2000);
  REFUSES("an entry point in the headers", KERNEL->entry = 0x40);
  REFUSES("a missing kernel", sections(SELF)[0].name[1] = 'x');
  REFUSES("a missing initramfs", sections(SELF)[1].name[1] = 'x');
  REFUSES("a missing command line", sections(SELF)[2].name[1] = 'x');
  REFUSES("two kernels", add_section(self, ".linux", AT_LINUX, KERNEL_FILE, 0, 0, 0));
  REFUSES("a stub section outside of the image", sections(SELF)[0].virtual_size = 0xffffffff);
  REFUSES("a zero inside the command line", self[AT_CMDLINE + 2] = 0);
  REFUSES("control characters in the command line", self[AT_CMDLINE + 2] = '\n');
  REFUSES("a command line that is too long",
          (sections(SELF)[2].virtual_size = 3000, memset(self + AT_CMDLINE, 'a', 3000)));

  current = "a correct image";
  self = make_image();
  put_code(self);
  reset(self);
  struct blob image, file = {self + AT_LINUX, KERNEL_FILE};
  entry_point entry;
  CHECK(!load_kernel(&services, file, &image, &entry));
  CHECK((u8 *)entry == pages + 0x1010 && image.size == KERNEL_IMAGE);
  CHECK(pages[0x1000] == 0xaa && pages[0x10ff] == 0xaa && pages[0x1100] == 0);
  CHECK(pages[0x2000] == 0xbb && pages[0x20ff] == 0xbb && pages[0x2100] == 0);
  CHECK(protections == 4);
  printf("PASS: loads %s\n", current);

  reset(self);
  current = "a kernel that returns";
  CHECK(efi_main(0, &table) == EFI_UNSUPPORTED);
  CHECK(started == 1 && !protocols && !pools);
  CHECK(loaded.image_base == self && !loaded.load_options && loaded.image_size == SELF_SIZE);
  printf("PASS: starts the kernel, and cleans up if it returns\n");
  free(self);

  // Random changes to both headers. Never start the result.
  current = "random changes";
  long rounds = count > 1 ? atol(arguments[1]) : 1000000, accepted = 0;
  srand(1);
  u8 *good = make_image();
  self = make_image();
  for (long i = 0; i < rounds; i++) {
    memcpy(self, good, SELF_SIZE);
    for (int n = 1 + rand() % 4; n > 0; n--) {
      u8 *header = self + (rand() % 2 ? AT_LINUX : 0);
      u32 at = rand() % 0x1c0 & ~3u, choice = rand() % 4;
      u32 values[] = {0xffffffff, 0x80000000u >> rand() % 32, rand(), 0};
      if (choice < 2) *(u32 *)(header + at) = values[rand() % 4];
      else header[at + rand() % 4] ^= 1 << rand() % 8;
    }
    reset(self);
    file = find_section((struct blob){self, SELF_SIZE}, ".linux\0\0");
    find_section((struct blob){self, SELF_SIZE}, ".initrd\0");
    if (file.size && !load_kernel(&services, file, &image, &entry)) accepted++;
  }
  CHECK(accepted > 0 && accepted < rounds);
  printf("PASS: %ld random changes, %ld still loaded\n", rounds, accepted);
  reset(self);
  free(good);
  free(self);
}
