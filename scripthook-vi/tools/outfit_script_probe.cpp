#define NOMINMAX
#include "../src/games/gta6/vi_script.h"
#include <windows.h>
#include <algorithm>
#include <cstdio>
#include <fstream>
#include <map>
#include <regex>
#include <string>
#include <unordered_set>
#include <vector>

// Read linked script bytecode without changing the running game. Only matches
// and nearby decoded calls are printed; the script contents stay in memory.
int main(int argc, char** argv) {
    if (argc != 3 && argc != 4 && argc != 5) return 2;
    DWORD pid = std::strtoul(argv[1], nullptr, 10);
    HANDLE process = OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    if (!process) { std::fprintf(stderr, "OpenProcess failed: %lu\n", GetLastError()); return 1; }
    auto read = [&](std::uintptr_t address, void* dest, std::size_t size) {
        SIZE_T got = 0;
        return ReadProcessMemory(process, reinterpret_cast<const void*>(address), dest, size, &got) && got == size;
    };
    std::ifstream log(argv[2]);
    std::regex linked(R"(script linked ([0-9A-Fa-f]+) name 0x([0-9A-Fa-f]+))");
    std::map<unsigned, std::uintptr_t> programs;
    for (std::string line; std::getline(log, line);) {
        std::smatch match;
        if (std::regex_search(line, match, linked))
            programs[std::stoul(match[2], nullptr, 16)] = std::stoull(match[1], nullptr, 16);
    }
    namespace sc = shvi::gta6::script;
    std::unordered_set<unsigned> targets = {
        0x3CF23FF6, 0x141CB0C3, 0x181B1544, 0xD67ACC2D, 0x3BA7EDF3,
        0x39D4343A, 0xA08C4EE2, 0x6AFB626B, 0x18CD978D, 0xDAF6AC13,
        0x2904DB44, 0x397A7C2F, 0x15793985, 0x64B4D967
    };
    if (argc == 4) {
        std::ifstream hashes(argv[3]);
        if (!hashes) { CloseHandle(process); return 2; }
        for (unsigned hash; hashes >> std::hex >> hash;) if (hash) targets.insert(hash);
    }
    std::size_t scanned = 0, hits = 0;
    for (const auto& [name, address] : programs) {
        unsigned char header[sc::program::kImports + sizeof(std::uintptr_t)] = {};
        if (!read(address, header, sizeof(header))) continue;
        unsigned actual = 0; std::uintptr_t code = 0, data = 0;
        std::memcpy(&actual, header + sc::program::kNameHash, sizeof(actual));
        std::memcpy(&code, header + sc::program::kCodeBase, sizeof(code));
        std::memcpy(&data, header + sc::program::kDataBase, sizeof(data));
        if (actual != name || !code) continue;
        const bool targeted = argc == 5 && name == std::strtoul(argv[3], nullptr, 16);
        const bool obfuscated = (header[sc::program::kFlags + 1] & 1) != 0;
        std::vector<std::uint8_t> bytes;
        if (data > code && data - code <= (64u << 20)) bytes.resize(data - code);
        if (bytes.empty() || !read(code, bytes.data(), bytes.size())) {
            // Some modules have separate code and constant maps. An exact
            // method-entry offset can still be decoded from a bounded window.
            if (!targeted) continue;
            const auto entry = static_cast<unsigned>(std::strtoul(argv[4], nullptr, 16));
            std::uint8_t window[768] = {};
            if (!read(code + entry, window, sizeof(window))) continue;
            for (unsigned at = 0; at < sizeof(window);) {
                const auto ins = sc::DecodeAt(window, sizeof(window), at, obfuscated, sc::kXboxKeys, sc::kXboxOpcodeMul);
                if (!ins || !ins->length) break;
                std::printf("entry site=%X case=%u a=%llX b=%llX kind=%u\n", entry + at, ins->caseId,
                            static_cast<unsigned long long>(ins->a), static_cast<unsigned long long>(ins->b),
                            static_cast<unsigned>(ins->kind));
                if (ins->kind == sc::CaseKind::Return) break;
                at += ins->length;
            }
            continue;
        }
        ++scanned;
        if (argc == 5) std::printf("readable program=%08X bytes=%zu\n", name, bytes.size());
        // Search a bounded section of the adjacent constants area, stopping at
        // a region boundary. Report offsets only, never raw memory contents.
        MEMORY_BASIC_INFORMATION region{};
        if (VirtualQueryEx(process, reinterpret_cast<const void*>(data), &region, sizeof(region)) == sizeof(region)
            && region.State == MEM_COMMIT && !(region.Protect & (PAGE_NOACCESS | PAGE_GUARD))) {
            const auto region_end = reinterpret_cast<std::uintptr_t>(region.BaseAddress) + region.RegionSize;
            const auto length = std::min<std::size_t>(region_end - data, 8u << 20);
            std::vector<std::uint8_t> constants(length);
            if (read(data, constants.data(), constants.size())) {
                for (std::size_t at = 0; at + sizeof(unsigned) <= constants.size(); ++at) {
                    unsigned word = 0;
                    std::memcpy(&word, constants.data() + at, sizeof(word));
                    if (targets.count(word)) {
                        ++hits;
                        std::printf("program=%08X data_offset=%zX target=%08X\n", name, at, word);
                    }
                }
            }
        }
        std::vector<sc::Instruction> instructions;
        sc::Walk(bytes.data(), bytes.size(), 0, obfuscated, sc::kXboxKeys, sc::kXboxOpcodeMul,
            [&](const sc::Instruction& instruction) { instructions.push_back(instruction); return true; });
        if (targeted) {
            unsigned importCount = 0;
            std::uintptr_t imports = 0;
            std::memcpy(&importCount, header + sc::program::kImportCount, sizeof(importCount));
            std::memcpy(&imports, header + sc::program::kImports, sizeof(imports));
            if (imports && importCount <= 128) {
                for (unsigned index = 0; index < importCount; ++index) {
                    const auto entry = imports + index * sc::import::kStride;
                    std::uintptr_t importedProgram = 0;
                    unsigned importedName = 0, firstType = 0, typeCount = 0;
                    if (!read(entry + sc::import::kProgram, &importedProgram, sizeof(importedProgram)) || !importedProgram ||
                        !read(entry + sc::import::kFirstType, &firstType, sizeof(firstType)) ||
                        !read(entry + sc::import::kTypeCount, &typeCount, sizeof(typeCount)) ||
                        !read(importedProgram + sc::program::kNameHash, &importedName, sizeof(importedName))) continue;
                    std::printf("import=%u program=%08X first_type=%X types=%u\n", index, importedName, firstType, typeCount);
                }
            }
            unsigned wanted = std::strtoul(argv[4], nullptr, 16);
            for (const auto& ins : instructions) {
                if (ins.offset + 160 < wanted || ins.offset > wanted + 80) continue;
                std::printf("site=%X case=%u a=%llX b=%llX kind=%u\n", ins.offset, ins.caseId,
                    static_cast<unsigned long long>(ins.a), static_cast<unsigned long long>(ins.b),
                    static_cast<unsigned>(ins.kind));
            }
        }
        for (std::size_t i = 0; i < instructions.size(); ++i) {
            const auto& ins = instructions[i];
            const unsigned a = static_cast<unsigned>(ins.a), b = static_cast<unsigned>(ins.b);
            for (unsigned target : {a, b}) {
                if (!targets.count(target)) continue;
                ++hits;
                std::printf("program=%08X site=%X case=%u target=%08X\n", name, ins.offset, ins.caseId, target);
                auto end = std::min(instructions.size(), i + 41);
                for (std::size_t j = i; j < end && instructions[j].offset - ins.offset <= 512; ++j) {
                    const auto& next = instructions[j];
                    if (next.kind == sc::CaseKind::Native) {
                        auto call = sc::NativeCallOf(next);
                        std::printf("  native site=%X handler_offset=%08X argc=%u retc=%u\n", call.site, call.handlerOffset, call.argc, call.retc);
                    }
                }
            }
        }
    }
    CloseHandle(process);
    std::printf("programs=%zu scanned=%zu targets=%zu matches=%zu\n", programs.size(), scanned, targets.size(), hits);
    return scanned ? 0 : 1;
}
