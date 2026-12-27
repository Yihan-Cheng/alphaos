/* Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md. */
#include <iostream>

int main(int argc, const char* argv[], const char* envp[]) {

    for(auto envp_iter = envp; *envp_iter != nullptr; ++envp_iter) {
        std::cout << *envp_iter << "\n";
    }

    return 0;
}
