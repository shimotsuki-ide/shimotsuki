// A line comment of the C++ sample.
#include <string>

namespace demo {
class Sample {
private:
    int limit = 42;
    std::string name = "hello";
public:
    int compute(int value) {
        int total = value + limit;
        return total;
    }
};

int main() {
    return 0;
}
