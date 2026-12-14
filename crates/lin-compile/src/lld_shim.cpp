// In-process entry point to LLD's ELF driver (COMPILER.md § Bundled linker). Built only with the `embedded-lld`
// feature (see build.rs). `lin` runs this in a child process of itself (`lin __lin-lld ...`), so
// lld's global state and its exit()-on-completion behaviour never touch the compiler process.
#include "lld/Common/Driver.h"
#include "llvm/Support/raw_ostream.h"

#include <vector>

LLD_HAS_DRIVER(elf)

extern "C" int lin_lld_elf_main(int argc, const char **argv) {
  std::vector<const char *> args(argv, argv + argc);
  // argv[0] is "ld.lld", which selects the GNU (ELF) flavour.
  lld::Result result =
      lld::lldMain(args, llvm::outs(), llvm::errs(), {{lld::Gnu, &lld::elf::link}});
  llvm::outs().flush();
  llvm::errs().flush();
  return result.retCode;
}
