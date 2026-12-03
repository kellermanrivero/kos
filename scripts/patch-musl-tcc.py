#!/usr/bin/env python3
"""Cintas aislantes 1 y 3 (cap. 39), sobre las copias DESPLEGADAS de los
headers de musl, más el config.h autosuficiente del fuente de tcc."""
import sys, os

H = sys.argv[1]

# Cinta 1: musl dice `typedef __builtin_va_list va_list;` y tcc 0.9.27
# no trae ese tipo. Se lo definimos (el va_list AAPCS64 de verdad).
p = os.path.join(H, "include/bits/alltypes.h")
s = open(p).read()
if "__DEFINED___builtin_va_list" not in s:
    anchor = "#if defined(__NEED_va_list) && !defined(__DEFINED_va_list)"
    shim = """#if defined(__TINYC__) && !defined(__DEFINED___builtin_va_list)
typedef struct { void *__stack, *__gr_top, *__vr_top; int __gr_offs, __vr_offs; } __builtin_va_list;
#define __DEFINED___builtin_va_list
#endif

""" + anchor
    s = s.replace(anchor, shim, 1)
    open(p, "w").write(s)
    print("alltypes.h: __builtin_va_list para tcc")

# Cinta 3: los builtins arm64 de tcc se llaman __va_start/__va_arg.
p = os.path.join(H, "include/stdarg.h")
s = open(p).read()
if "__TINYC__" not in s:
    old = """#define va_start(v,l)   __builtin_va_start(v,l)
#define va_end(v)       __builtin_va_end(v)
#define va_arg(v,l)     __builtin_va_arg(v,l)
#define va_copy(d,s)    __builtin_va_copy(d,s)"""
    new = """#ifdef __TINYC__
#define va_start(v,l)   __va_start(v,l)
#define va_end(v)       ((void)0)
#define va_arg(v,l)     __va_arg(v,l)
#define va_copy(d,s)    ((d)=(s))
#else
""" + old + "\n#endif"
    s = s.replace(old, new, 1)
    open(p, "w").write(s)
    print("stdarg.h: __va_start/__va_arg para tcc")

# El stdarg.h del propio tcc, inmune a la doble definición de va_list.
p = os.path.join(H, "lib/tcc/include/stdarg.h")
s = open(p).read()
if "__DEFINED_va_list" not in s:
    old = """#elif defined(__aarch64__)
typedef struct {"""
    new = """#elif defined(__aarch64__)
#ifndef __DEFINED_va_list
#define __DEFINED_va_list
typedef struct {"""
    s = s.replace(old, new, 1)
    s = s.replace("""} va_list;
#define va_start(ap, last) __va_start(ap, last)""",
                  """} va_list;
#endif
#define va_start(ap, last) __va_start(ap, last)""", 1)
    open(p, "w").write(s)
    print("stdarg.h de tcc: guardas __DEFINED_va_list")

# config.h autosuficiente: configure metía estas rutas por CFLAGS, y el
# autocompilado dentro de K OS las necesita en el archivo.
p = os.path.join(H, "tcc-src/config.h")
s = open(p).read()
if "CONFIG_TCC_SYSINCLUDEPATHS" not in s:
    s += """/* rutas de la casa K OS (cap. 39) */
#ifndef CONFIG_TCC_SYSINCLUDEPATHS
# define CONFIG_TCC_SYSINCLUDEPATHS "/host/include:/host/lib/tcc/include"
#endif
#ifndef CONFIG_TCC_LIBPATHS
# define CONFIG_TCC_LIBPATHS "/host/lib"
#endif
#ifndef CONFIG_TCC_CRTPREFIX
# define CONFIG_TCC_CRTPREFIX "/host/lib"
#endif
#ifndef CONFIG_TCC_ELFINTERP
# define CONFIG_TCC_ELFINTERP "/lib/ld-musl-aarch64.so.1"
#endif
"""
    open(p, "w").write(s)
    print("config.h: rutas autosuficientes")
