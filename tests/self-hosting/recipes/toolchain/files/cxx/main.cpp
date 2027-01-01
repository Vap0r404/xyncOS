#include <openssl/evp.h>

#include <iostream>
#include <print>
#include <stdexcept>
#include <thread>

int main() {
    int sum = 0;
#pragma omp parallel for reduction(+ : sum)
    for (int i = 1; i <= 100; i++) sum += i;
    std::string text;
    std::thread([&] {
        try {
            throw std::runtime_error("hello");
        } catch (const std::exception &error) {
            text = error.what();
        }
    }).join();
    std::println("{} from C++ {} {}", text, sum, EVP_MD_get_size(EVP_sha256()));
}
