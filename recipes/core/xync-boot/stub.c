// The program at the start of a unified kernel image (UKI).
//
// xync-mkuki appends the kernel, the initramfs and the command line to this file as
// PE sections. The firmware or shim checks the signature of the whole file before
// starting it, so everything in those sections is trusted. This program loads the
// kernel from its section and starts the kernel's own EFI entry point.
//
// The kernel is not passed to the firmware's LoadImage(), which would want a second
// signature on it. Any command line from the boot loader is ignored, because nothing
// has checked it.
//
// The signature already covers all input. The checks here are a second line of
// defense, for a kernel or a tool that makes a broken image. tests/xync-stub runs this
// file on the build host with broken images and a memory checker.

typedef unsigned char u8;
typedef unsigned short u16;
typedef unsigned int u32;
typedef unsigned long long u64;
typedef u64 efi_status;
typedef void *efi_handle;

#define EFIAPI __attribute__((ms_abi))
#define EFI_ERROR(code) ((1ULL << 63) | (code))
#define EFI_SUCCESS 0
#define EFI_LOAD_ERROR EFI_ERROR(1)
#define EFI_INVALID_PARAMETER EFI_ERROR(2)
#define EFI_UNSUPPORTED EFI_ERROR(3)
#define EFI_BUFFER_TOO_SMALL EFI_ERROR(5)

#define PAGE_SIZE 4096ULL
// COMMAND_LINE_SIZE of x86 kernels, with the final zero.
#define MAX_CMDLINE 2047
#define ALLOCATE_ANY_PAGES 0
#define EFI_LOADER_CODE 1
#define EFI_LOADER_DATA 2
#define EFI_MEMORY_RP 0x2000ULL
#define EFI_MEMORY_XP 0x4000ULL
#define EFI_MEMORY_RO 0x20000ULL

struct guid {
  u32 a;
  u16 b, c;
  u8 d[8];
};

struct text_output {
  void *reset;
  efi_status(EFIAPI *output_string)(struct text_output *, const u16 *);
};

struct boot_services {
  u8 header[24];
  void *raise_tpl, *restore_tpl;
  efi_status(EFIAPI *allocate_pages)(u32 type, u32 memory_type, u64 pages, u64 *address);
  efi_status(EFIAPI *free_pages)(u64 address, u64 pages);
  void *get_memory_map;
  efi_status(EFIAPI *allocate_pool)(u32 memory_type, u64 size, void **buffer);
  efi_status(EFIAPI *free_pool)(void *buffer);
  void *create_event, *set_timer, *wait_for_event, *signal_event;
  void *close_event, *check_event, *install_protocol_interface;
  void *reinstall_protocol_interface, *uninstall_protocol_interface;
  efi_status(EFIAPI *handle_protocol)(efi_handle, const struct guid *, void **interface);
  void *reserved, *register_protocol_notify, *locate_handle, *locate_device_path;
  void *install_configuration_table, *load_image, *start_image, *exit, *unload_image;
  void *exit_boot_services, *get_next_monotonic_count;
  efi_status(EFIAPI *stall)(u64 microseconds);
  void *set_watchdog_timer, *connect_controller, *disconnect_controller;
  void *open_protocol, *close_protocol, *open_protocol_information;
  void *protocols_per_handle, *locate_handle_buffer;
  efi_status(EFIAPI *locate_protocol)(const struct guid *, void *registration, void **interface);
  efi_status(EFIAPI *install_multiple_protocol_interfaces)(efi_handle *, ...);
  efi_status(EFIAPI *uninstall_multiple_protocol_interfaces)(efi_handle, ...);
};

struct system_table {
  u8 header[24];
  u16 *firmware_vendor;
  u32 firmware_revision;
  efi_handle console_in_handle;
  void *console_in;
  efi_handle console_out_handle;
  struct text_output *console_out;
  efi_handle standard_error_handle;
  void *standard_error, *runtime_services;
  struct boot_services *boot_services;
};

struct loaded_image {
  u32 revision;
  efi_handle parent;
  struct system_table *system_table;
  efi_handle device;
  void *file_path, *reserved;
  u32 load_options_size;
  void *load_options;
  u8 *image_base;
  u64 image_size;
  u32 image_code_type, image_data_type;
  void *unload;
};

struct load_file2 {
  efi_status(EFIAPI *load_file)(struct load_file2 *, void *path, u8 boot_policy, u64 *size,
                                void *buffer);
};

struct memory_attributes {
  void *get;
  efi_status(EFIAPI *set)(struct memory_attributes *, u64 base, u64 size, u64 attributes);
  efi_status(EFIAPI *clear)(struct memory_attributes *, u64 base, u64 size, u64 attributes);
};

typedef efi_status(EFIAPI *entry_point)(efi_handle, struct system_table *);

// PE format, as far as it is needed here.

struct pe_header {
  u32 signature;
  u16 machine, section_count;
  u32 timestamp, symbol_table, symbol_count;
  u16 optional_header_size, characteristics;
  // The optional header for 64-bit images.
  u16 magic;
  u8 linker_version[2];
  u32 code_size, data_size, bss_size, entry, code_base;
  u64 image_base;
  u32 section_alignment, file_alignment;
  u16 versions[6];
  u32 reserved, image_size, headers_size;
} __attribute__((packed));

struct pe_section {
  char name[8];
  u32 virtual_size, virtual_address, raw_size, raw_offset;
  u32 relocations, line_numbers;
  u16 relocation_count, line_number_count;
  u32 characteristics;
};

#define PE_SIGNATURE 0x4550
#define PE_MACHINE_X86_64 0x8664
#define PE_MAGIC_64 0x20b
#define PE_SECTION_EXECUTE 0x20000000

struct blob {
  u8 *data;
  u64 size;
};

// Describes this program to shim, which can block versions with known flaws.
// Increase the second field of the last line after fixing a Secure Boot bypass.
__attribute__((used, section(".sbat"))) static const char sbat[] =
    "sbat,1,SBAT Version,sbat,1,https://github.com/rhboot/shim/blob/main/SBAT.md\n"
    "xync-stub,1,xyncOS,xync-stub," STUB_VERSION ",https://github.com/Vap0r404/xyncOS\n";

static const struct guid loaded_image_guid = {
    0x5b1b31a1, 0x9562, 0x11d2, {0x8e, 0x3f, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b}};
static const struct guid device_path_guid = {
    0x09576e91, 0x6d3f, 0x11d2, {0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b}};
static const struct guid load_file2_guid = {
    0x4006c0c1, 0xfcb3, 0x403e, {0x99, 0x6d, 0x4a, 0x6c, 0x87, 0x24, 0xe0, 0x6d}};
static const struct guid memory_attributes_guid = {
    0xf4560cf6, 0x40ec, 0x4b4a, {0xa1, 0x92, 0xbf, 0x1d, 0x57, 0xd0, 0xb1, 0x89}};

// The device path at which Linux looks for its initramfs (LINUX_EFI_INITRD_MEDIA_GUID).
static struct {
  u8 type, subtype, length[2];
  struct guid guid;
  u8 end[4];
} __attribute__((packed)) initrd_path = {
    4, 3, {20, 0},
    {0x5568e427, 0x68fc, 0x4f3d, {0xac, 0x74, 0xca, 0x55, 0x52, 0x31, 0xcc, 0x68}},
    {0x7f, 0xff, 4, 0}};

static struct blob initrd;
static struct load_file2 initrd_loader;

#ifndef STUB_TEST
// The compiler may call these two.
void *memcpy(void *to, const void *from, u64 size) {
  void *start = to;
  __asm__ volatile("rep movsb" : "+D"(to), "+S"(from), "+c"(size) : : "memory");
  return start;
}

void *memset(void *to, int value, u64 size) {
  void *start = to;
  __asm__ volatile("rep stosb" : "+D"(to), "+c"(size) : "a"(value) : "memory");
  return start;
}

#endif

static u64 round_up(u64 size) { return (size + PAGE_SIZE - 1) & ~(PAGE_SIZE - 1); }

// Return the PE header if the image has a complete one for x86-64.
static struct pe_header *parse_pe(struct blob image) {
  if (image.size < 0x40 || image.data[0] != 'M' || image.data[1] != 'Z') return 0;
  u64 offset = *(u32 *)(image.data + 0x3c);
  if (offset % 4 || offset + sizeof(struct pe_header) > image.size) return 0;
  struct pe_header *pe = (struct pe_header *)(image.data + offset);
  // The optional header starts 24 bytes into the PE header. Its fixed part has 112.
  u64 end = offset + 24 + pe->optional_header_size + pe->section_count * sizeof(struct pe_section);
  if (pe->signature != PE_SIGNATURE || pe->machine != PE_MACHINE_X86_64 ||
      pe->magic != PE_MAGIC_64 || pe->optional_header_size < 112 ||
      pe->optional_header_size % 4 || end > image.size)
    return 0;
  return pe;
}

static struct pe_section *sections(struct pe_header *pe) {
  return (struct pe_section *)((u8 *)pe + 24 + pe->optional_header_size);
}

// Find a section of this program as it is in memory. The name must have 8 bytes.
// A section that is there twice counts as missing.
static struct blob find_section(struct blob self, const char *name) {
  struct blob found = {0, 0};
  struct pe_header *pe = parse_pe(self);
  for (u32 i = 0; pe && i < pe->section_count; i++) {
    struct pe_section *section = &sections(pe)[i];
    u32 same = 0;
    while (same < 8 && section->name[same] == name[same]) same++;
    if (same < 8) continue;
    if (found.data || (u64)section->virtual_address + section->virtual_size > self.size)
      return (struct blob){0, 0};
    found.data = self.data + section->virtual_address;
    found.size = section->virtual_size;
  }
  return found;
}

static EFIAPI efi_status load_initrd(struct load_file2 *this, void *path, u8 boot_policy,
                                     u64 *size, void *buffer) {
  (void)this, (void)path;
  if (boot_policy) return EFI_UNSUPPORTED;
  if (!size) return EFI_INVALID_PARAMETER;
  u64 available = *size;
  *size = initrd.size;
  if (!buffer || available < initrd.size) return EFI_BUFFER_TOO_SMALL;
  memcpy(buffer, initrd.data, initrd.size);
  return EFI_SUCCESS;
}

// Check that the kernel's sections are inside the file and the image, in order and
// without overlap, and that it starts in one with code.
static int valid_layout(struct pe_header *pe, struct blob file) {
  u64 end = pe->headers_size;
  int entry_found = 0;
  if (end > file.size) return 0;
  for (u32 i = 0; i < pe->section_count; i++) {
    struct pe_section *section = &sections(pe)[i];
    u64 start = section->virtual_address;
    if (start < end || (u64)section->raw_offset + section->raw_size > file.size) return 0;
    end = start + section->virtual_size;
    if ((section->characteristics & PE_SECTION_EXECUTE) && pe->entry >= start && pe->entry < end)
      entry_found = 1;
  }
  return entry_found && end <= pe->image_size;
}

// Make code read-only and everything else not executable, if the firmware can. The
// kernel sets up its own protection later, so a firmware that refuses is not an error.
static void protect(struct memory_attributes *attributes, struct pe_header *pe,
                    struct blob image) {
  for (u32 i = 0; i < pe->section_count; i++)
    if (sections(pe)[i].virtual_address % PAGE_SIZE) return;
  u64 address = (u64)image.data;
  attributes->set(attributes, address, image.size, EFI_MEMORY_XP);
  for (u32 i = 0; i < pe->section_count; i++) {
    struct pe_section *section = &sections(pe)[i];
    u64 size = round_up(section->virtual_size);
    if (!size || !(section->characteristics & PE_SECTION_EXECUTE)) continue;
    attributes->set(attributes, address + section->virtual_address, size, EFI_MEMORY_RO);
    attributes->clear(attributes, address + section->virtual_address, size, EFI_MEMORY_XP);
  }
}

// Copy the kernel's sections to where they belong. A kernel relocates itself, so
// there are no relocations to apply.
static efi_status load_kernel(struct boot_services *boot, struct blob file, struct blob *image,
                              entry_point *entry) {
  struct pe_header *pe = parse_pe(file);
  if (!pe || !valid_layout(pe, file)) return EFI_LOAD_ERROR;

  u64 address = 0;
  image->size = round_up(pe->image_size);
  efi_status status = boot->allocate_pages(ALLOCATE_ANY_PAGES, EFI_LOADER_CODE,
                                           image->size / PAGE_SIZE, &address);
  if (status) return status;
  image->data = (u8 *)address;

  struct memory_attributes *attributes = 0;
  if (boot->locate_protocol(&memory_attributes_guid, 0, (void **)&attributes)) attributes = 0;
  if (attributes)
    attributes->clear(attributes, address, image->size, EFI_MEMORY_RO | EFI_MEMORY_RP);

  memset(image->data, 0, image->size);
  memcpy(image->data, file.data, pe->headers_size);
  for (u32 i = 0; i < pe->section_count; i++) {
    struct pe_section *section = &sections(pe)[i];
    u64 size = section->raw_size < section->virtual_size ? section->raw_size
                                                         : section->virtual_size;
    memcpy(image->data + section->virtual_address, file.data + section->raw_offset, size);
  }
  if (attributes) protect(attributes, pe, *image);
  *entry = (entry_point)(image->data + pe->entry);
  return EFI_SUCCESS;
}

static efi_status fail(struct system_table *system, const u16 *message, efi_status status) {
  system->console_out->output_string(system->console_out, message);
  system->boot_services->stall(5000000);
  return status;
}

EFIAPI efi_status efi_main(efi_handle handle, struct system_table *system) {
  struct boot_services *boot = system->boot_services;
  struct loaded_image *loaded;
  efi_status status = boot->handle_protocol(handle, &loaded_image_guid, (void **)&loaded);
  if (status) return fail(system, L"xync-stub: no information about this image\r\n", status);

  struct blob self = {loaded->image_base, loaded->image_size};
  struct blob kernel = find_section(self, ".linux\0\0");
  struct blob cmdline = find_section(self, ".cmdline");
  initrd = find_section(self, ".initrd\0");
  if (!kernel.size || !cmdline.size || !initrd.size)
    return fail(system, L"xync-stub: this image is incomplete\r\n", EFI_LOAD_ERROR);

  // The kernel expects UTF-16, and xync-mkuki only accepts printable ASCII. The section
  // may end with zeros.
  while (cmdline.size && !cmdline.data[cmdline.size - 1]) cmdline.size--;
  if (cmdline.size > MAX_CMDLINE)
    return fail(system, L"xync-stub: the command line is too long\r\n", EFI_LOAD_ERROR);
  for (u64 i = 0; i < cmdline.size; i++)
    if (cmdline.data[i] < ' ' || cmdline.data[i] > '~')
      return fail(system, L"xync-stub: the command line is damaged\r\n", EFI_LOAD_ERROR);
  u16 *options;
  status = boot->allocate_pool(EFI_LOADER_DATA, (cmdline.size + 1) * 2, (void **)&options);
  if (status) return fail(system, L"xync-stub: out of memory\r\n", status);
  for (u64 i = 0; i < cmdline.size; i++) options[i] = cmdline.data[i];
  options[cmdline.size] = 0;

  struct blob image;
  entry_point entry;
  status = load_kernel(boot, kernel, &image, &entry);
  if (status) {
    boot->free_pool(options);
    return fail(system, L"xync-stub: cannot load the kernel\r\n", status);
  }

  initrd_loader.load_file = load_initrd;
  efi_handle initrd_handle = 0;
  status = boot->install_multiple_protocol_interfaces(
      &initrd_handle, &device_path_guid, &initrd_path, &load_file2_guid, &initrd_loader, (void *)0);
  if (status) {
    boot->free_pages((u64)image.data, image.size / PAGE_SIZE);
    boot->free_pool(options);
    return fail(system, L"xync-stub: cannot offer the initramfs\r\n", status);
  }

  // The kernel looks at its handle to find itself and its command line.
  struct loaded_image original = *loaded;
  loaded->image_base = image.data;
  loaded->image_size = image.size;
  loaded->load_options = options;
  loaded->load_options_size = (cmdline.size + 1) * 2;
  status = entry(handle, system);

  // The kernel only returns if it could not start. This program is unloaded next, so
  // leave nothing behind that points to it. The kernel's memory stays allocated,
  // because the kernel may have left pointers to itself.
  *loaded = original;
  boot->uninstall_multiple_protocol_interfaces(initrd_handle, &device_path_guid, &initrd_path,
                                               &load_file2_guid, &initrd_loader, (void *)0);
  boot->free_pool(options);
  return fail(system, L"xync-stub: the kernel did not start\r\n", status ? status : EFI_LOAD_ERROR);
}
