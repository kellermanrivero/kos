#!/usr/bin/env python3
"""Cinta aislante 2 (cap. 39): enseña a arm64-link.c de tcc 0.9.27 la
familia de relocaciones LDST*_ABS_LO12_NC que emite el GCC moderno."""
import sys

path = sys.argv[1]
s = open(path).read()
if "LDST64_ABS_LO12_NC" in s:
    print("arm64-link.c ya parcheado")
    sys.exit(0)

CASES = """        case R_AARCH64_LDST8_ABS_LO12_NC:
        case R_AARCH64_LDST16_ABS_LO12_NC:
        case R_AARCH64_LDST32_ABS_LO12_NC:
        case R_AARCH64_LDST64_ABS_LO12_NC:
        case R_AARCH64_LDST128_ABS_LO12_NC:
"""

# 1) code_reloc y 2) gotplt_entry_type: junto a ADD_ABS_LO12_NC.
s = s.replace("""        case R_AARCH64_ADD_ABS_LO12_NC:
        case R_AARCH64_ADR_GOT_PAGE:""",
              "        case R_AARCH64_ADD_ABS_LO12_NC:\n" + CASES +
              "        case R_AARCH64_ADR_GOT_PAGE:", 1)
s = s.replace("""        case R_AARCH64_ADD_ABS_LO12_NC:
        case R_AARCH64_GLOB_DAT:""",
              "        case R_AARCH64_ADD_ABS_LO12_NC:\n" + CASES +
              "        case R_AARCH64_GLOB_DAT:", 1)

# 3) relocate(): el imm12 del LDR/STR, escalado por el tamaño del acceso.
s = s.replace("""        case R_AARCH64_ADD_ABS_LO12_NC:
            write32le(ptr, ((read32le(ptr) & 0xffc003ff) |
                            (val & 0xfff) << 10));
            return;""",
"""        case R_AARCH64_ADD_ABS_LO12_NC:
            write32le(ptr, ((read32le(ptr) & 0xffc003ff) |
                            (val & 0xfff) << 10));
            return;
        case R_AARCH64_LDST8_ABS_LO12_NC:
            write32le(ptr, ((read32le(ptr) & 0xffc003ff) |
                            (val & 0xfff) << 10));
            return;
        case R_AARCH64_LDST16_ABS_LO12_NC:
            write32le(ptr, ((read32le(ptr) & 0xffc003ff) |
                            (val & 0xffe) << 9));
            return;
        case R_AARCH64_LDST32_ABS_LO12_NC:
            write32le(ptr, ((read32le(ptr) & 0xffc003ff) |
                            (val & 0xffc) << 8));
            return;
        case R_AARCH64_LDST64_ABS_LO12_NC:
            write32le(ptr, ((read32le(ptr) & 0xffc003ff) |
                            (val & 0xff8) << 7));
            return;
        case R_AARCH64_LDST128_ABS_LO12_NC:
            write32le(ptr, ((read32le(ptr) & 0xffc003ff) |
                            (val & 0xff0) << 6));
            return;""", 1)

open(path, "w").write(s)
print("arm64-link.c parcheado: 5 relocaciones nuevas")
