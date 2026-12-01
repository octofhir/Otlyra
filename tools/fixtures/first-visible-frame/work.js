benchmarkMark('defer-start');
var deadline = performance.now() + 1000;
var checksum = 1;
while (performance.now() < deadline) {
  for (var index = 0; index < 2048; index++) {
    checksum = (checksum * 31 + index) | 0;
  }
}
document.documentElement.setAttribute('class', 'done');
document.getElementById('status').textContent = 'Deferred script complete: ' + checksum;
benchmarkMark('defer-end');
